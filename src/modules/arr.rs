use log::{debug, info, warn};
use percent_encoding::percent_decode_str;
use serde_json::Value;
use std::collections::HashMap;
use std::error::Error;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

/// How long a lookup without a match is remembered before it may be repeated.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);

/// `Ok(None)`: the services answered but know no such file.
/// `Err`: a service could not be queried, so a retry may succeed.
pub type LookupResult = Result<Option<Lookup>, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct Lookup {
    pub details: String,
    pub state: Option<String>,
}

pub struct Service {
    base: String,
    key: String,
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl Service {
    /// `base` is the service root, e.g. `http://localhost:8989`.
    pub fn new(base: &str, key: &str) -> Self {
        Service {
            base: base.trim_end_matches('/').to_string(),
            key: key.to_string(),
        }
    }

    fn from_env(name: &str, url_var: &str, key_var: &str) -> Option<Self> {
        let base = env_nonempty(url_var)?;
        let key = env_nonempty(key_var)?;
        info!("{name} lookup enabled ({base}).");
        Some(Service::new(&base, &key))
    }

    fn get(&self, endpoint: &str) -> Result<Value, Box<dyn Error>> {
        let url = format!("{}/api/v3/{}", self.base, endpoint);
        debug!("GET {url}");

        let mut response = ureq::get(&url)
            .header("X-Api-Key", &self.key)
            .config()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .call()?;
        Ok(response.body_mut().read_json::<Value>()?)
    }
}

pub struct Arr {
    sonarr: Option<Service>,
    radarr: Option<Service>,
    cache: HashMap<String, (Instant, LookupResult)>,
}

impl Arr {
    pub fn new(sonarr: Option<Service>, radarr: Option<Service>) -> Self {
        Arr {
            sonarr,
            radarr,
            cache: HashMap::new(),
        }
    }

    pub fn from_env() -> Self {
        let arr = Arr::new(
            Service::from_env("Sonarr", "SONARR_URL", "SONARR_API_KEY"),
            Service::from_env("Radarr", "RADARR_URL", "RADARR_API_KEY"),
        );

        if arr.sonarr.is_none() && arr.radarr.is_none() {
            warn!("Neither Sonarr nor Radarr is configured; using mpv's media-title only.");
        }

        arr
    }

    /// Moves lookups onto a worker thread so slow HTTP never blocks the caller.
    /// Paths sent to the returned channel are answered via `done(path, result)`.
    pub fn spawn_worker(
        mut self,
        mut done: impl FnMut(String, LookupResult) + Send + 'static,
    ) -> Sender<String> {
        let (tx, rx) = mpsc::channel::<String>();
        thread::spawn(move || {
            for path in rx {
                let result = self.lookup(&path);
                done(path, result);
            }
        });
        tx
    }

    pub fn lookup(&mut self, mpv_path: &str) -> LookupResult {
        if let Some((at, found)) = self.cache.get(mpv_path)
            && (matches!(found, Ok(Some(_))) || at.elapsed() < RETRY_AFTER)
        {
            return found.clone();
        }

        debug!("Looking up: {mpv_path}");

        let result = match self.resolve(mpv_path) {
            Ok(Some(found)) => {
                info!(
                    "Matched: {} {}",
                    found.details,
                    found.state.as_deref().unwrap_or("")
                );
                Ok(Some(found))
            }
            Ok(None) => {
                warn!("No Sonarr/Radarr match for: {mpv_path}");
                Ok(None)
            }
            Err(error) => {
                warn!("Sonarr/Radarr lookup failed: {error}");
                Err(error.to_string())
            }
        };

        self.cache
            .insert(mpv_path.to_string(), (Instant::now(), result.clone()));
        result
    }

    fn resolve(&self, mpv_path: &str) -> Result<Option<Lookup>, Box<dyn Error>> {
        if self.sonarr.is_none() && self.radarr.is_none() {
            return Ok(None);
        }
        if mpv_path.is_empty()
            || mpv_path.starts_with("http://")
            || mpv_path.starts_with("https://")
        {
            debug!("Skipping lookup for stream/empty path: {mpv_path:?}");
            return Ok(None);
        }

        let path = if mpv_path.contains("://") {
            percent_decode_str(mpv_path)
                .decode_utf8_lossy()
                .into_owned()
        } else {
            mpv_path.to_string()
        };
        let comps = components(&path);

        // Try both services; one being down must not hide a match from the other.
        let sonarr = self.sonarr.as_ref().map(|s| find_episode(s, &comps));
        if let Some(Ok(Some(found))) = sonarr {
            return Ok(Some(found));
        }
        let radarr = self.radarr.as_ref().map(|r| find_movie(r, &comps));
        if let Some(Ok(Some(found))) = radarr {
            return Ok(Some(found));
        }

        match (sonarr, radarr) {
            (Some(Err(e)), _) | (_, Some(Err(e))) => Err(e),
            _ => Ok(None),
        }
    }
}

/// Lower-cased path components, accepting both `/` and `\` separators.
pub fn components(path: &str) -> Vec<String> {
    path.replace('\\', "/")
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// True if `mpv_comps` ends with `folder` followed by the components of `relative`.
pub fn ends_with_tail(mpv_comps: &[String], folder: &str, relative: &str) -> bool {
    let mut tail = vec![folder.to_string()];
    tail.extend(components(relative));
    mpv_comps.ends_with(&tail)
}

fn find_episode(sonarr: &Service, comps: &[String]) -> Result<Option<Lookup>, Box<dyn Error>> {
    let series_list = sonarr.get("series")?;

    for series in series_list.as_array().into_iter().flatten() {
        let (Some(id), Some(title), Some(path)) = (
            series["id"].as_u64(),
            series["title"].as_str(),
            series["path"].as_str(),
        ) else {
            continue;
        };

        let Some(folder) = components(path).pop() else {
            continue;
        };
        if !comps.contains(&folder) {
            continue;
        }

        debug!("Sonarr candidate series: {title} (folder {folder:?})");

        let files = sonarr.get(&format!("episodefile?seriesId={id}"))?;
        for file in files.as_array().into_iter().flatten() {
            let (Some(file_id), Some(relative)) =
                (file["id"].as_u64(), file["relativePath"].as_str())
            else {
                continue;
            };

            if ends_with_tail(comps, &folder, relative) {
                debug!("Sonarr file match: {relative}");

                let episodes =
                    sonarr.get(&format!("episode?seriesId={id}&episodeFileId={file_id}"))?;
                let state = episode_label(&episodes, file_id);

                return Ok(Some(Lookup {
                    details: title.to_string(),
                    state,
                }));
            }
        }

        debug!("Series {title} found, but no episode file matched the path.");
    }

    Ok(None)
}

/// Label such as "S01E02 · Title" for the lowest-numbered episode in `file_id`
/// (multi-episode files contain several).
pub fn episode_label(episodes: &Value, file_id: u64) -> Option<String> {
    let episode = episodes
        .as_array()?
        .iter()
        .filter(|e| e["episodeFileId"].as_u64() == Some(file_id))
        .min_by_key(|e| {
            (
                e["seasonNumber"].as_u64().unwrap_or(0),
                e["episodeNumber"].as_u64().unwrap_or(0),
            )
        })?;
    let season = episode["seasonNumber"].as_u64()?;
    let number = episode["episodeNumber"].as_u64()?;
    let label = format!("S{season:02}E{number:02}");

    Some(match episode["title"].as_str().filter(|t| !t.is_empty()) {
        Some(t) => format!("{label} · {t}"),
        None => label,
    })
}

fn find_movie(radarr: &Service, comps: &[String]) -> Result<Option<Lookup>, Box<dyn Error>> {
    let movies = radarr.get("movie")?;

    for movie in movies.as_array().into_iter().flatten() {
        let (Some(title), Some(path), Some(relative)) = (
            movie["title"].as_str(),
            movie["path"].as_str(),
            movie["movieFile"]["relativePath"].as_str(),
        ) else {
            continue;
        };

        let Some(folder) = components(path).pop() else {
            continue;
        };

        if ends_with_tail(comps, &folder, relative) {
            debug!("Radarr file match: {title}");

            let details = match movie["year"].as_u64().filter(|y| *y > 0) {
                Some(year) => format!("{title} ({year})"),
                None => title.to_string(),
            };
            return Ok(Some(Lookup {
                details,
                state: None,
            }));
        }
    }

    Ok(None)
}
