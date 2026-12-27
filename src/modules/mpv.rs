//! Watches mpv over its JSON IPC socket using property observation.
//!
//! Instead of polling, the watcher asks mpv to push property changes. The
//! playback position is queried only when it jumps (file start, seek, pause
//! toggle) and is extrapolated in between.

use interprocess::local_socket::{Stream, prelude::*};

#[cfg(target_os = "windows")]
use interprocess::local_socket::GenericNamespaced;

#[cfg(target_os = "linux")]
use interprocess::local_socket::GenericFilePath;

use log::{debug, info};
use serde_json::{Value, json};

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// `request_id` of `playback-time` queries.
const POSITION_REQUEST: u64 = 1;

/// Properties observed for the lifetime of a connection.
const OBSERVED: [&str; 8] = [
    "idle-active",
    "media-title",
    "path",
    "working-directory",
    "pause",
    "duration",
    "speed",
    "paused-for-cache",
];

/// What mpv is currently playing.
#[derive(Clone, Debug, PartialEq)]
pub struct Playback {
    pub media_title: String,
    /// Absolute path or URL of the current file.
    pub path: String,
    /// Position in seconds at the time of the snapshot.
    pub position: f64,
    pub duration: Option<f64>,
    pub paused: bool,
    /// Stalled while waiting for the network.
    pub buffering: bool,
    /// Playback rate; 1.0 is normal.
    pub speed: f64,
}

/// What the watcher reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// `None` means nothing is playing or mpv is not running.
    Playback(Option<Playback>),
    /// mpv is running, but this process may not connect to it.
    AccessDenied,
}

/// What to do after handling a line from mpv.
#[derive(Debug, Default, PartialEq)]
pub struct Reaction {
    /// Send [`Observer::position_request`].
    pub request_position: bool,
    /// State changed; a new [`Observer::snapshot`] may be available.
    pub changed: bool,
}

/// Protocol state for one mpv connection, independent of I/O.
#[derive(Debug, Default)]
pub struct Observer {
    idle: Option<bool>,
    media_title: Option<String>,
    path: Option<String>,
    working_directory: Option<String>,
    paused: Option<bool>,
    duration: Option<f64>,
    speed: Option<f64>,
    buffering: bool,
    /// Last measured position and when it was measured.
    position: Option<(f64, Instant)>,
}

impl Observer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Commands to send right after connecting.
    pub fn initial_commands() -> Vec<String> {
        OBSERVED
            .iter()
            .enumerate()
            .map(|(i, name)| json!({ "command": ["observe_property", i + 1, name] }).to_string())
            .chain([Self::position_request()])
            .collect()
    }

    pub fn position_request() -> String {
        json!({ "command": ["get_property", "playback-time"], "request_id": POSITION_REQUEST })
            .to_string()
    }

    /// Handles one line received from mpv.
    pub fn handle_line(&mut self, line: &str, now: Instant) -> Reaction {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Reaction::default();
        };

        match message["event"].as_str() {
            Some("property-change") => self.property_changed(&message, now),
            Some("start-file") => {
                self.position = None;
                Reaction::default()
            }
            Some("playback-restart") => Reaction {
                request_position: true,
                changed: false,
            },
            Some(_) => Reaction::default(),
            None if message["request_id"].as_u64() == Some(POSITION_REQUEST) => {
                match message["data"].as_f64() {
                    Some(position) => {
                        self.position = Some((position, now));
                        Reaction {
                            request_position: false,
                            changed: true,
                        }
                    }
                    None => Reaction::default(),
                }
            }
            None => Reaction::default(),
        }
    }

    fn property_changed(&mut self, message: &Value, now: Instant) -> Reaction {
        let data = &message["data"];
        let string = || data.as_str().map(str::to_owned);
        let mut request_position = false;

        match message["name"].as_str() {
            Some("idle-active") => self.idle = data.as_bool(),
            Some("media-title") => self.media_title = string(),
            Some("path") => self.path = string(),
            Some("working-directory") => self.working_directory = string(),
            Some("duration") => self.duration = data.as_f64(),
            Some(name @ ("pause" | "speed" | "paused-for-cache")) => {
                // The rate of progress changes: settle the position extrapolated
                // at the old rate, then confirm it with mpv.
                self.position = self.estimated_position(now).map(|p| (p, now));
                match name {
                    "pause" => self.paused = data.as_bool(),
                    "speed" => self.speed = data.as_f64().filter(|s| *s > 0.0),
                    _ => self.buffering = data.as_bool().unwrap_or(false),
                }
                request_position = true;
            }
            _ => return Reaction::default(),
        }

        Reaction {
            request_position,
            changed: true,
        }
    }

    fn speed(&self) -> f64 {
        self.speed.unwrap_or(1.0)
    }

    fn estimated_position(&self, now: Instant) -> Option<f64> {
        let (position, at) = self.position?;
        Some(match self.paused {
            Some(false) if !self.buffering => {
                position + now.saturating_duration_since(at).as_secs_f64() * self.speed()
            }
            _ => position,
        })
    }

    /// `Some(None)` when nothing is playing, `Some(Some(_))` while playing,
    /// and `None` while the state is still incomplete (e.g. a file is loading).
    pub fn snapshot(&self, now: Instant) -> Option<Option<Playback>> {
        if self.idle? {
            return Some(None);
        }

        let (Some(media_title), Some(paused), Some(position)) = (
            self.media_title.as_ref(),
            self.paused,
            self.estimated_position(now),
        ) else {
            return None;
        };

        let path = self.path.as_deref().unwrap_or_default();
        let path = if is_relative_file(path) {
            let cwd = self.working_directory.as_deref().unwrap_or_default();
            Path::new(cwd).join(path).to_string_lossy().into_owned()
        } else {
            path.to_string()
        };

        Some(Some(Playback {
            media_title: media_title.clone(),
            path,
            position,
            duration: self.duration,
            paused,
            buffering: self.buffering,
            speed: self.speed(),
        }))
    }
}

fn is_relative_file(path: &str) -> bool {
    !path.is_empty() && !path.contains("://") && !Path::new(path).is_absolute()
}

fn connect(socket: &str) -> io::Result<Stream> {
    #[cfg(target_os = "windows")]
    {
        Stream::connect(socket.to_ns_name::<GenericNamespaced>()?)
    }

    #[cfg(target_os = "linux")]
    {
        let path = if socket.starts_with('/') {
            socket.to_string()
        } else {
            format!("/tmp/{socket}")
        };
        Stream::connect(path.to_fs_name::<GenericFilePath>()?)
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = socket;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported operating system",
        ))
    }
}

/// Spawns a thread that keeps a connection to mpv and reports playback state
/// to `sink`.
pub fn spawn_watcher(socket: String, mut sink: impl FnMut(Update) + Send + 'static) {
    thread::spawn(move || {
        loop {
            match connect(&socket) {
                Ok(stream) => {
                    info!("Connected to mpv.");
                    if let Err(e) = watch(stream, &mut sink) {
                        debug!("mpv connection error: {e}");
                    }
                    info!("Disconnected from mpv.");
                    sink(Update::Playback(None));
                }
                Err(e) => {
                    debug!("mpv unavailable: {e}");
                    if e.kind() == io::ErrorKind::PermissionDenied {
                        sink(Update::AccessDenied);
                    }
                }
            }
            thread::sleep(RECONNECT_DELAY);
        }
    });
}

/// Runs until mpv closes the connection.
fn watch(stream: Stream, sink: &mut impl FnMut(Update)) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut observer = Observer::new();

    for command in Observer::initial_commands() {
        writeln!(reader.get_mut(), "{command}")?;
    }

    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }

        let now = Instant::now();
        let reaction = observer.handle_line(&String::from_utf8_lossy(&line), now);

        if reaction.request_position {
            writeln!(reader.get_mut(), "{}", Observer::position_request())?;
        }
        if reaction.changed
            && let Some(snapshot) = observer.snapshot(now)
        {
            sink(Update::Playback(snapshot));
        }
    }
}
