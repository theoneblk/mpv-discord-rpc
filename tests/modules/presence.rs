use mpv_discord_rpc::modules::arr::Lookup;
use mpv_discord_rpc::modules::mpv::Playback;
use mpv_discord_rpc::modules::presence::{Desired, Shown, Tracker, build_lines};

fn playback(paused: bool, position: f64, duration: Option<f64>) -> Playback {
    Playback {
        media_title: "file.mkv".into(),
        path: "/m/file.mkv".into(),
        position,
        duration,
        paused,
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

    tracker.on_lookup("/m/file.mkv", Some(episode()));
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
    tracker.on_lookup("/m/file.mkv", None);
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

    tracker.on_lookup("/m/file.mkv", Some(episode()));
    assert_eq!(tracker.desired(), Desired::Pending);
}

#[test]
fn tracker_clears_when_playback_stops_and_relooks_up_nothing() {
    let mut tracker = Tracker::new();
    tracker.on_playback(Some(playback(false, 0.0, None)), 1000);
    tracker.on_lookup("/m/file.mkv", None);
    assert_eq!(tracker.on_playback(None, 1001), None);
    assert_eq!(tracker.desired(), Desired::Clear);

    // Same file again: the earlier result is reused, no new request.
    assert_eq!(
        tracker.on_playback(Some(playback(false, 0.0, None)), 1002),
        None
    );
    assert!(matches!(tracker.desired(), Desired::Show(_)));
}
