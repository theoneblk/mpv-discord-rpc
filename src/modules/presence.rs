//! Decides what Discord should show, independent of I/O.

use crate::modules::arr::{Lookup, LookupResult, RETRY_AFTER};
use crate::modules::mpv::Playback;

use discord_rich_presence::activity;

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Seconds the computed start time may drift before it counts as a seek.
const SEEK_TOLERANCE: i64 = 2;

/// Discord's limit for the details and state lines, in UTF-16 code units.
const MAX_LINE: usize = 128;

const PAUSED_SUFFIX: &str = " (paused)";

/// Shortens `text` to at most `max` UTF-16 code units, marking the cut with "…".
fn truncate(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_string();
    }
    let mut used = 1; // the ellipsis
    let kept: String = text
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= max
        })
        .collect();
    format!("{}…", kept.trim_end())
}

/// Returns the Discord (details, state) lines, within Discord's length limit.
pub fn build_lines(media_title: &str, known: Option<&Lookup>, paused: bool) -> (String, String) {
    let (details, label) = match known {
        Some(l) => (l.details.clone(), l.state.clone()),
        None => (media_title.to_string(), None),
    };

    let state = match (label, paused) {
        (Some(l), true) => truncate(&l, MAX_LINE - PAUSED_SUFFIX.len()) + PAUSED_SUFFIX,
        (Some(l), false) => truncate(&l, MAX_LINE),
        (None, true) => "Paused".to_string(),
        (None, false) => "Playing".to_string(),
    };

    (truncate(&details, MAX_LINE), state)
}

/// A presence as sent to Discord. Kept so unchanged state is not resent
/// (Discord rate-limits activity changes).
#[derive(Debug, PartialEq)]
pub struct Shown {
    pub details: String,
    pub state: String,
    /// Playback (start, end) as Unix seconds, in real time at the current speed;
    /// `None` while paused or buffering, or for live streams.
    pub timestamps: Option<(i64, i64)>,
    pub speed: f64,
}

impl Shown {
    /// `observed_at` is the Unix time at which `playback` was captured.
    pub fn new(playback: &Playback, known: Option<&Lookup>, observed_at: i64) -> Self {
        let (details, state) = build_lines(&playback.media_title, known, playback.paused);
        let timestamps = playback
            .duration
            .filter(|d| !playback.paused && !playback.buffering && *d > 0.0)
            .map(|duration| {
                let start = observed_at - (playback.position / playback.speed) as i64;
                (start, start + (duration / playback.speed) as i64)
            });
        Self {
            details,
            state,
            timestamps,
            speed: playback.speed,
        }
    }

    /// True if `self` differs from `previous` enough to be worth sending.
    pub fn differs_from(&self, previous: Option<&Shown>) -> bool {
        let Some(previous) = previous else {
            return true;
        };
        if self.details != previous.details || self.state != previous.state {
            return true;
        }
        match (self.timestamps, previous.timestamps) {
            (Some((a, _)), Some((b, _))) => {
                // Near the start of a file a speed change only moves the end.
                self.speed != previous.speed || (a - b).abs() > SEEK_TOLERANCE
            }
            (a, b) => a.is_some() != b.is_some(),
        }
    }

    pub fn to_activity(&self) -> activity::Activity<'_> {
        let assets = activity::Assets::new()
            .large_image("static")
            .large_text("MEDIA PLAYER");

        let mut presence = activity::Activity::new()
            .activity_type(activity::ActivityType::Watching)
            .status_display_type(activity::StatusDisplayType::Name)
            .assets(assets)
            .details(&self.details)
            .state(&self.state)
            .name("mpv");

        if let Some((start, end)) = self.timestamps {
            presence = presence.timestamps(activity::Timestamps::new().start(start).end(end));
        }
        presence
    }
}

/// What the presence should be right now.
#[derive(Debug, PartialEq)]
pub enum Desired {
    /// Nothing is playing.
    Clear,
    Show(Shown),
    /// The Sonarr/Radarr lookup for the current file is still running;
    /// keep the current presence rather than flash the raw title.
    Pending,
}

/// Combines mpv playback state with lookup results.
#[derive(Debug, Default)]
pub struct Tracker {
    /// Current playback and the Unix time it was observed.
    playback: Option<(Playback, i64)>,
    /// Path of the latest requested lookup and, once known, its result.
    lookup: Option<(String, Option<Option<Lookup>>)>,
    /// When to repeat the latest lookup, if it failed.
    retry_at: Option<Instant>,
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records new playback state (`None`: nothing playing).
    /// Returns a path that needs a lookup.
    pub fn on_playback(&mut self, playback: Option<Playback>, observed_at: i64) -> Option<String> {
        let Some(playback) = playback else {
            self.playback = None;
            return None;
        };
        let path = playback.path.clone();
        self.playback = Some((playback, observed_at));

        let requested = self.lookup.as_ref().is_some_and(|(p, _)| *p == path);
        if requested {
            return None;
        }
        self.lookup = Some((path.clone(), None));
        self.retry_at = None;
        Some(path)
    }

    /// Records a finished lookup. Results for a stale path are ignored.
    pub fn on_lookup(&mut self, path: &str, result: LookupResult, now: Instant) {
        if let Some((requested, slot)) = &mut self.lookup
            && requested == path
        {
            self.retry_at = result.is_err().then(|| now + RETRY_AFTER);
            *slot = Some(result.unwrap_or(None));
        }
    }

    /// Returns the current file's path once its failed lookup is due for a retry.
    /// The raw title stays up until the retry is answered.
    pub fn due_retry(&mut self, now: Instant) -> Option<String> {
        let (playback, _) = self.playback.as_ref()?;
        self.retry_at.take_if(|at| *at <= now)?;
        Some(playback.path.clone())
    }

    pub fn desired(&self) -> Desired {
        let Some((playback, observed_at)) = &self.playback else {
            return Desired::Clear;
        };
        match &self.lookup {
            Some((path, Some(known))) if *path == playback.path => {
                Desired::Show(Shown::new(playback, known.as_ref(), *observed_at))
            }
            _ => Desired::Pending,
        }
    }
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
