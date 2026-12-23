use mpv_discord_rpc::modules::arr::Lookup;
use mpv_discord_rpc::modules::arr::RETRY_AFTER;
use mpv_discord_rpc::modules::mpv::Playback;
use mpv_discord_rpc::modules::presence::{Desired, Shown, Tracker, build_lines};
use std::time::{Duration, Instant};

fn playback(paused: bool, position: f64, duration: Option<f64>) -> Playback {
    Playback {
        media_title: "file.mkv".into(),
        path: "/m/file.mkv".into(),
        position,
        duration,
        paused,
        buffering: false,
        speed: 1.0,
    }
}

fn episode() -> Lookup {
    Lookup {
        details: "Show".into(),
        state: Some("S01E02 · Pilot".into()),
    }
}

#[test]
fn lines_without_lookup_use_media_title() {
    assert_eq!(
        build_lines("Title", None, false),
        ("Title".into(), "Playing".into())
    );
    assert_eq!(
        build_lines("Title", None, true),
        ("Title".into(), "Paused".into())
    );
}

#[test]
fn lines_with_lookup_use_label() {
    let known = episode();
    assert_eq!(
        build_lines("x", Some(&known), false),
        ("Show".into(), "S01E02 · Pilot".into())
    );
    assert_eq!(
        build_lines("x", Some(&known), true),
        ("Show".into(), "S01E02 · Pilot (paused)".into())
    );
}

#[test]
fn movie_lookup_without_label_uses_play_state() {
    let movie = Lookup {
        details: "Film (2020)".into(),
        state: None,
    };
    assert_eq!(
        build_lines("x", Some(&movie), true),
        ("Film (2020)".into(), "Paused".into())
    );
}

#[test]
fn timestamps_only_while_playing_with_duration() {
    assert_eq!(
        Shown::new(&playback(false, 10.0, Some(100.0)), None, 1000).timestamps,
        Some((990, 1090))
    );
    assert_eq!(
        Shown::new(&playback(true, 10.0, Some(100.0)), None, 1000).timestamps,
        None
    );
    assert_eq!(
        Shown::new(&playback(false, 10.0, None), None, 1000).timestamps,
        None
    );
    assert_eq!(
        Shown::new(&playback(false, 10.0, Some(0.0)), None, 1000).timestamps,
        None
    );
}

#[test]
fn steady_playback_is_not_resent() {
    let first = Shown::new(&playback(false, 10.0, Some(100.0)), None, 1000);
    // Five seconds later, five seconds further in: same start time.
    let later = Shown::new(&playback(false, 15.0, Some(100.0)), None, 1005);
    assert!(!later.differs_from(Some(&first)));
}

#[test]
fn seek_pause_and_first_show_are_sent() {
    let first = Shown::new(&playback(false, 10.0, Some(100.0)), None, 1000);
    assert!(first.differs_from(None));

    let seeked = Shown::new(&playback(false, 60.0, Some(100.0)), None, 1001);
    assert!(seeked.differs_from(Some(&first)));

    let paused = Shown::new(&playback(true, 10.0, Some(100.0)), None, 1000);
    assert!(paused.differs_from(Some(&first)));
}

#[test]
fn small_drift_is_tolerated() {
    let first = Shown::new(&playback(false, 10.0, Some(100.0)), None, 1000);
    let drifted = Shown::new(&playback(false, 12.0, Some(100.0)), None, 1004);
    assert!(!drifted.differs_from(Some(&first)));
}

#[test]
fn tracker_waits_for_lookup_then_shows_it() {
    let mut tracker = Tracker::new();
    assert_eq!(tracker.desired(), Desired::Clear);

    let wanted = tracker.on_playback(Some(playback(false, 0.0, Some(100.0))), 1000);
    assert_eq!(wanted.as_deref(), Some("/m/file.mkv"));
    assert_eq!(tracker.desired(), Desired::Pending);

    tracker.on_lookup("/m/file.mkv", Ok(Some(episode())), Instant::now());
    let Desired::Show(shown) = tracker.desired() else {
        panic!("expected Show")
    };
    assert_eq!(shown.details, "Show");
    assert_eq!(shown.timestamps, Some((1000, 1100)));
}

#[test]
fn tracker_requests_each_path_once() {
    let mut tracker = Tracker::new();
    assert!(
        tracker
            .on_playback(Some(playback(false, 0.0, None)), 1000)
            .is_some()
    );
    assert!(
        tracker
            .on_playback(Some(playback(true, 3.0, None)), 1003)
            .is_none()
    );
}

#[test]
fn tracker_shows_raw_title_when_lookup_finds_nothing() {
    let mut tracker = Tracker::new();
    tracker.on_playback(Some(playback(true, 0.0, None)), 1000);
    tracker.on_lookup("/m/file.mkv", Ok(None), Instant::now());
    let Desired::Show(shown) = tracker.desired() else {
        panic!("expected Show")
    };
    assert_eq!(
        (shown.details.as_str(), shown.state.as_str()),
        ("file.mkv", "Paused")
    );
}

#[test]
fn tracker_ignores_stale_lookup() {
    let mut tracker = Tracker::new();
    tracker.on_playback(Some(playback(false, 0.0, None)), 1000);

    let mut next = playback(false, 0.0, None);
    next.path = "/m/next.mkv".into();
    assert_eq!(
        tracker.on_playback(Some(next), 1001).as_deref(),
        Some("/m/next.mkv")
    );

    tracker.on_lookup("/m/file.mkv", Ok(Some(episode())), Instant::now());
    assert_eq!(tracker.desired(), Desired::Pending);
}

#[test]
fn tracker_clears_when_playback_stops_and_relooks_up_nothing() {
    let mut tracker = Tracker::new();
    tracker.on_playback(Some(playback(false, 0.0, None)), 1000);
    tracker.on_lookup("/m/file.mkv", Ok(None), Instant::now());
    assert_eq!(tracker.on_playback(None, 1001), None);
    assert_eq!(tracker.desired(), Desired::Clear);

    // Same file again: the earlier result is reused, no new request.
    assert_eq!(
        tracker.on_playback(Some(playback(false, 0.0, None)), 1002),
        None
    );
    assert!(matches!(tracker.desired(), Desired::Show(_)));
}

#[test]
fn failed_lookup_is_retried_while_playing() {
    let now = Instant::now();
    let mut tracker = Tracker::new();
    tracker.on_playback(Some(playback(false, 0.0, None)), 1000);
    tracker.on_lookup("/m/file.mkv", Err("down".into()), now);

    assert_eq!(
        tracker.due_retry(now + RETRY_AFTER - Duration::from_secs(1)),
        None
    );

    tracker.on_playback(None, 1000);
    assert_eq!(
        tracker.due_retry(now + RETRY_AFTER),
        None,
        "nothing playing"
    );

    tracker.on_playback(Some(playback(false, 0.0, None)), 1000);
    let due = tracker.due_retry(now + RETRY_AFTER);
    assert_eq!(due.as_deref(), Some("/m/file.mkv"));
    assert_eq!(
        tracker.due_retry(now + RETRY_AFTER),
        None,
        "already requested"
    );
    assert!(matches!(tracker.desired(), Desired::Show(s) if s.details == "file.mkv"));

    tracker.on_lookup("/m/file.mkv", Ok(Some(episode())), now + RETRY_AFTER);
    assert!(matches!(tracker.desired(), Desired::Show(s) if s.details == "Show"));
    assert_eq!(tracker.due_retry(now + RETRY_AFTER * 3), None);
}

#[test]
fn unmatched_lookup_is_not_retried() {
    let now = Instant::now();
    let mut tracker = Tracker::new();
    tracker.on_playback(Some(playback(false, 0.0, None)), 1000);
    tracker.on_lookup("/m/file.mkv", Ok(None), now);
    assert_eq!(tracker.due_retry(now + RETRY_AFTER * 2), None);
}

#[test]
fn timestamps_follow_speed() {
    let normal = Shown::new(&playback(false, 0.0, Some(300.0)), None, 1000);
    let mut fast = playback(false, 0.0, Some(300.0));
    fast.speed = 1.5;
    let at_start = Shown::new(&fast, None, 1000);
    assert_eq!(at_start.timestamps, Some((1000, 1200)));
    assert!(at_start.differs_from(Some(&normal)));

    // 60 real seconds later, 90 seconds have played: nothing to resend.
    fast.position = 90.0;
    let later = Shown::new(&fast, None, 1060);
    assert_eq!(later.timestamps, Some((1000, 1200)));
    assert!(!later.differs_from(Some(&at_start)));
}

#[test]
fn buffering_hides_the_timer() {
    let mut stalled = playback(false, 10.0, Some(100.0));
    let before = Shown::new(&stalled, None, 1000);
    stalled.buffering = true;
    let shown = Shown::new(&stalled, None, 1000);
    assert_eq!(shown.timestamps, None);
    assert!(shown.differs_from(Some(&before)));
}

#[test]
fn long_lines_fit_discords_limit() {
    let units = |s: &str| s.encode_utf16().count();

    let exact = "x".repeat(128);
    assert_eq!(build_lines(&exact, None, false).0, exact);

    for long in ["x".repeat(129), "é".repeat(200), "🎬".repeat(100)] {
        let lookup = Lookup {
            details: long.clone(),
            state: Some(long),
        };
        for paused in [false, true] {
            let (details, state) = build_lines("", Some(&lookup), paused);
            assert!((127..=128).contains(&units(&details)), "{details}");
            assert!((127..=128).contains(&units(&state)), "{state}");
            assert!(details.ends_with('…'));
            assert!(state.ends_with(if paused { "… (paused)" } else { "…" }));
        }
    }
}
