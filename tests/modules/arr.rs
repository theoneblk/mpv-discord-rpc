use mpv_discord_rpc::modules::arr::{
    Arr, Lookup, Service, components, ends_with_tail, episode_label,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

/// Minimal HTTP server answering `GET /api/v3/<endpoint>` from `routes`.
/// Unknown endpoints get a 404. Returns the base URL.
fn fake_service(routes: Vec<(&'static str, Value)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut has_key = false;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                has_key |= header.to_ascii_lowercase().starts_with("x-api-key: secret");
                if header.trim().is_empty() {
                    break;
                }
            }

            let target = request_line.split_whitespace().nth(1).unwrap_or("");
            let endpoint = target.trim_start_matches("/api/v3/");
            let body = routes
                .iter()
                .find(|(e, _)| *e == endpoint)
                .filter(|_| has_key)
                .map(|(_, v)| v.to_string());

            let (status, body) = match body {
                Some(b) => ("200 OK", b),
                None => ("404 Not Found", "{}".to_string()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });

    base
}

fn sonarr() -> String {
    fake_service(vec![
        (
            "series",
            json!([
                {"id": 1, "title": "Other Show", "path": "/tv/Other Show"},
                {"id": 2, "title": "The Show", "path": "/tv/The Show"},
            ]),
        ),
        (
            "episodefile?seriesId=2",
            json!([{"id": 20, "relativePath": "Season 01/The Show - S01E03.mkv"}]),
        ),
        (
            "episode?seriesId=2&episodeFileId=20",
            json!([{"episodeFileId": 20, "seasonNumber": 1, "episodeNumber": 3, "title": "Third"}]),
        ),
    ])
}

fn radarr() -> String {
    fake_service(vec![(
        "movie",
        json!([{
            "title": "A Film", "year": 2021, "path": "/movies/A Film (2021)",
            "movieFile": {"relativePath": "A Film (2021).mkv"}
        }]),
    )])
}

/// A port with nothing listening, to simulate a service that is down.
fn dead_service() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

#[test]
fn components_normalize_separators_and_case() {
    assert_eq!(
        components(r"D:\TV\Show\Season 01\Ep.MKV"),
        ["d:", "tv", "show", "season 01", "ep.mkv"]
    );
}

#[test]
fn tail_match_ignores_differing_library_roots() {
    // Sonarr sees /tv/Show, mpv sees a mount of the same library elsewhere.
    let mpv = components("/mnt/nas/media/tv/Show/Season 01/Show - S01E01.mkv");
    let folder = components("/tv/Show").pop().unwrap();
    assert!(ends_with_tail(&mpv, &folder, "Season 01/Show - S01E01.mkv"));
    assert!(!ends_with_tail(
        &mpv,
        &folder,
        "Season 01/Show - S01E02.mkv"
    ));
    assert!(!ends_with_tail(
        &mpv,
        "other",
        "Season 01/Show - S01E01.mkv"
    ));
}

#[test]
fn episode_label_picks_first_episode_of_file() {
    let episodes = json!([
        {"episodeFileId": 7, "seasonNumber": 1, "episodeNumber": 3, "title": "Third"},
        {"episodeFileId": 7, "seasonNumber": 1, "episodeNumber": 2, "title": "Second"},
        {"episodeFileId": 8, "seasonNumber": 1, "episodeNumber": 1, "title": "Other"},
    ]);
    assert_eq!(
        episode_label(&episodes, 7).as_deref(),
        Some("S01E02 · Second")
    );
}

#[test]
fn episode_label_without_title() {
    let episodes =
        json!([{"episodeFileId": 1, "seasonNumber": 2, "episodeNumber": 10, "title": ""}]);
    assert_eq!(episode_label(&episodes, 1).as_deref(), Some("S02E10"));
    assert_eq!(episode_label(&episodes, 9), None);
}

#[test]
fn finds_episode_through_sonarr() {
    let mut arr = Arr::new(Some(Service::new(&sonarr(), "secret")), None);
    assert_eq!(
        arr.lookup("/mnt/media/tv/The Show/Season 01/The Show - S01E03.mkv"),
        Ok(Some(Lookup {
            details: "The Show".into(),
            state: Some("S01E03 · Third".into())
        }))
    );
}

#[test]
fn finds_movie_through_radarr_with_windows_path() {
    let mut arr = Arr::new(
        None,
        Some(Service::new(&format!("{}/", radarr()), "secret")),
    );
    assert_eq!(
        arr.lookup(r"M:\Movies\A Film (2021)\A Film (2021).mkv"),
        Ok(Some(Lookup {
            details: "A Film (2021)".into(),
            state: None
        }))
    );
}

#[test]
fn sonarr_down_still_tries_radarr() {
    let mut arr = Arr::new(
        Some(Service::new(&dead_service(), "secret")),
        Some(Service::new(&radarr(), "secret")),
    );
    let found = arr.lookup("/media/movies/A Film (2021)/A Film (2021).mkv");
    assert_eq!(
        found.unwrap().map(|l| l.details).as_deref(),
        Some("A Film (2021)")
    );
}

#[test]
fn no_match_and_streams_return_none() {
    let mut arr = Arr::new(
        Some(Service::new(&sonarr(), "secret")),
        Some(Service::new(&radarr(), "secret")),
    );
    assert_eq!(arr.lookup("/home/u/Downloads/random.mkv"), Ok(None));
    assert_eq!(arr.lookup("https://example.com/stream.m3u8"), Ok(None));
    assert_eq!(arr.lookup(""), Ok(None));
}

#[test]
fn wrong_api_key_is_a_failure_not_a_missing_match() {
    let mut arr = Arr::new(Some(Service::new(&sonarr(), "wrong")), None);
    assert!(
        arr.lookup("/tv/The Show/Season 01/The Show - S01E03.mkv")
            .is_err()
    );
}

#[test]
fn worker_answers_on_its_own_thread() {
    let (tx, rx) = mpsc::channel();
    let arr = Arr::new(None, Some(Service::new(&radarr(), "secret")));
    let requests = arr.spawn_worker(move |path, result| tx.send((path, result)).unwrap());

    let path = "/m/A Film (2021)/A Film (2021).mkv".to_string();
    requests.send(path.clone()).unwrap();
    let (answered, result) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(answered, path);
    assert_eq!(result.unwrap().unwrap().details, "A Film (2021)");
}
