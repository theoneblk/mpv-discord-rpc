use mpv_discord_rpc::modules::mpv::{Observer, Playback, Reaction};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn change(name: &str, data: Value) -> String {
    json!({ "event": "property-change", "id": 1, "name": name, "data": data }).to_string()
}

fn position_reply(position: f64) -> String {
    json!({ "request_id": 1, "error": "success", "data": position }).to_string()
}

/// Observer that has seen a full set of properties for a playing file.
fn playing(now: Instant) -> Observer {
    let mut o = Observer::new();
    for line in [
        change("idle-active", json!(false)),
        change("media-title", json!("Title")),
        change("path", json!("clip.mkv")),
        change("working-directory", json!("/videos")),
        change("pause", json!(false)),
        change("duration", json!(100.0)),
        position_reply(10.0),
    ] {
        o.handle_line(&line, now);
    }
    o
}

#[test]
fn initial_commands_observe_properties_and_query_position() {
    let commands: Vec<Value> = Observer::initial_commands()
        .iter()
        .map(|c| serde_json::from_str(c).unwrap())
        .collect();
    let observed: Vec<&str> = commands
        .iter()
        .filter(|c| c["command"][0] == "observe_property")
        .map(|c| c["command"][2].as_str().unwrap())
        .collect();
    for name in [
        "idle-active",
        "media-title",
        "path",
        "pause",
        "duration",
        "speed",
        "paused-for-cache",
    ] {
        assert!(observed.contains(&name), "{name} not observed");
    }
    assert_eq!(commands.last().unwrap()["command"][1], "playback-time");
}

#[test]
fn snapshot_resolves_relative_path() {
    let now = Instant::now();
    assert_eq!(
        playing(now).snapshot(now),
        Some(Some(Playback {
            media_title: "Title".into(),
            path: "/videos/clip.mkv".into(),
            position: 10.0,
            duration: Some(100.0),
            paused: false,
            buffering: false,
            speed: 1.0,
        }))
    );
}

#[test]
fn absolute_paths_and_urls_are_kept() {
    let now = Instant::now();
    for path in ["/abs/clip.mkv", "https://host/stream"] {
        let mut o = playing(now);
        o.handle_line(&change("path", json!(path)), now);
        assert_eq!(o.snapshot(now).unwrap().unwrap().path, path);
    }
}

#[test]
fn snapshot_waits_for_complete_state() {
    let now = Instant::now();
    let mut o = Observer::new();
    assert_eq!(o.snapshot(now), None);
    o.handle_line(&change("idle-active", json!(false)), now);
    o.handle_line(&change("media-title", json!("Title")), now);
    o.handle_line(&change("pause", json!(false)), now);
    assert_eq!(o.snapshot(now), None, "no position yet");
}

#[test]
fn idle_means_nothing_playing() {
    let now = Instant::now();
    let mut o = playing(now);
    o.handle_line(&change("idle-active", json!(true)), now);
    assert_eq!(o.snapshot(now), Some(None));
}

#[test]
fn position_is_extrapolated_while_playing() {
    let start = Instant::now();
    let o = playing(start);
    let later = start + Duration::from_secs(5);
    let position = o.snapshot(later).unwrap().unwrap().position;
    assert!((position - 15.0).abs() < 1e-6, "{position}");
}

#[test]
fn pause_freezes_position_and_requests_fresh_one() {
    let start = Instant::now();
    let mut o = playing(start);

    let paused_at = start + Duration::from_secs(4);
    let reaction = o.handle_line(&change("pause", json!(true)), paused_at);
    assert_eq!(
        reaction,
        Reaction {
            request_position: true,
            changed: true
        }
    );

    let much_later = start + Duration::from_secs(60);
    let snap = o.snapshot(much_later).unwrap().unwrap();
    assert!(snap.paused);
    assert!((snap.position - 14.0).abs() < 1e-6, "{}", snap.position);
}

#[test]
fn speed_change_scales_position_from_then_on() {
    let start = Instant::now();
    let mut o = playing(start);

    let faster_at = start + Duration::from_secs(4);
    let reaction = o.handle_line(&change("speed", json!(1.5)), faster_at);
    assert!(reaction.request_position && reaction.changed);

    let snap = o.snapshot(faster_at + Duration::from_secs(10));
    let snap = snap.unwrap().unwrap();
    assert_eq!(snap.speed, 1.5);
    assert!((snap.position - 29.0).abs() < 1e-6, "{}", snap.position);
}

#[test]
fn buffering_freezes_position_until_it_ends() {
    let start = Instant::now();
    let mut o = playing(start);

    let stalled_at = start + Duration::from_secs(4);
    let reaction = o.handle_line(&change("paused-for-cache", json!(true)), stalled_at);
    assert!(reaction.request_position && reaction.changed);

    let resumed_at = stalled_at + Duration::from_secs(30);
    let snap = o.snapshot(resumed_at).unwrap().unwrap();
    assert!(snap.buffering && !snap.paused);
    assert!((snap.position - 14.0).abs() < 1e-6, "{}", snap.position);

    o.handle_line(&change("paused-for-cache", json!(false)), resumed_at);
    let snap = o.snapshot(resumed_at + Duration::from_secs(1));
    let snap = snap.unwrap().unwrap();
    assert!(!snap.buffering);
    assert!((snap.position - 15.0).abs() < 1e-6, "{}", snap.position);
}

#[test]
fn seek_requests_position() {
    let now = Instant::now();
    let mut o = playing(now);
    let reaction = o.handle_line(r#"{"event":"playback-restart"}"#, now);
    assert!(reaction.request_position);

    o.handle_line(&position_reply(70.0), now);
    assert_eq!(o.snapshot(now).unwrap().unwrap().position, 70.0);
}

#[test]
fn new_file_hides_state_until_position_known() {
    let now = Instant::now();
    let mut o = playing(now);
    o.handle_line(r#"{"event":"start-file","playlist_entry_id":2}"#, now);
    assert_eq!(o.snapshot(now), None);
}

#[test]
fn ignores_noise() {
    let now = Instant::now();
    let mut o = playing(now);
    for line in [
        "not json",
        r#"{"event":"audio-reconfig"}"#,
        r#"{"request_id":0,"error":"success","data":null}"#,
        r#"{"request_id":1,"error":"property unavailable"}"#,
        &change("unrelated", json!(1)),
    ] {
        assert_eq!(o.handle_line(line, now), Reaction::default(), "{line}");
    }
}

/// Full I/O path: the watcher connects to a fake mpv socket and reports playback.
#[cfg(target_os = "linux")]
#[test]
fn watcher_reports_playback_from_socket() {
    use mpv_discord_rpc::modules::mpv::{Update, spawn_watcher};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    let socket = std::env::temp_dir().join(format!("mpv-rpc-test-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();

    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        for line in BufReader::new(stream).lines() {
            let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let reply = match request["command"][2].as_str() {
                Some("idle-active") => change("idle-active", json!(false)),
                Some("media-title") => change("media-title", json!("Socket Title")),
                Some("path") => change("path", json!("/v/a.mkv")),
                Some("pause") => change("pause", json!(true)),
                Some("duration") => change("duration", json!(50.0)),
                Some(_) => continue,
                None => position_reply(7.0),
            };
            writeln!(writer, "{reply}").unwrap();
        }
    });

    let (tx, rx) = mpsc::channel();
    spawn_watcher(socket.to_string_lossy().into_owned(), move |p| {
        let _ = tx.send(p);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let last = loop {
        let p = rx
            .recv_timeout(deadline - Instant::now())
            .expect("no playback reported");
        if let Update::Playback(Some(p)) = p
            && p.paused
            && p.path == "/v/a.mkv"
        {
            break p;
        }
    };
    assert_eq!(last.media_title, "Socket Title");
    assert_eq!(last.position, 7.0);
    let _ = std::fs::remove_file(&socket);
}
