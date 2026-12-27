use mpv_discord_rpc::modules::{
    arr::{Arr, LookupResult},
    discord::Discord,
    elevate,
    mpv::{self, Update},
    parent_watch,
    presence::{Desired, Shown, Tracker, unix_now},
};

use single_instance::SingleInstance;

use log::{debug, error, info, warn};

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, RecvTimeoutError},
};
use std::time::{Duration, Instant};

/// Optional compile-time defaults, baked in from `.env` by `build.rs`.
const DEFAULT_APP_ID: Option<&str> = option_env!("DISCORD_APP_ID");
const DEFAULT_MPV_SOCKET: Option<&str> = option_env!("MPV_SOCKET");

const INSTANCE_NAME: &str = "mpv-discord-rich-presence";

/// The git tag, plus commit details when not exactly on one.
const VERSION: &str = env!("VERGEN_GIT_DESCRIBE");

/// Upper bound between checks of the shutdown flag and Discord reconnects.
const TICK: Duration = Duration::from_secs(1);

enum Event {
    Mpv(Update),
    Lookup(String, LookupResult),
}

fn load_env() -> Option<PathBuf> {
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        let path = dir.join(".env");
        if dotenvy::from_path(&path).is_ok() {
            return Some(path);
        }
    }

    dotenvy::dotenv().ok()
}

/// Runtime environment first, then the compile-time default.
fn setting(name: &str, default: Option<&str>) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| default.map(str::to_string))
}

/// Brings Discord in line with `desired`, skipping redundant updates.
fn apply(discord: &mut Discord, desired: Desired, last_shown: &mut Option<Shown>) {
    match desired {
        Desired::Pending => {}
        Desired::Clear => {
            if last_shown.take().is_some() {
                info!("Playback stopped or mpv closed. Clearing presence.");
                discord.clear_activity();
            }
        }
        Desired::Show(shown) => {
            if shown.differs_from(last_shown.as_ref()) && discord.is_connected() {
                info!("Now showing: {} | {}", shown.details, shown.state);
                if discord.set_activity(shown.to_activity()) {
                    *last_shown = Some(shown);
                }
            }
        }
    }
}

fn main() -> ExitCode {
    // Discord falls back to /tmp, notably when started through sudo, but the
    // client library only searches directories named by variables.
    #[cfg(target_os = "linux")]
    if std::env::var_os("TEMP").is_none() {
        // SAFETY: no other threads exist yet.
        unsafe { std::env::set_var("TEMP", "/tmp") };
    }

    let env_path = load_env();

    let mut logger = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,discord_rich_presence=error"),
    );
    if let Some(pipe) = elevate::log_pipe() {
        // Pipes are uncolored by default, but this one ends up in a terminal.
        logger
            .target(env_logger::Target::Pipe(pipe))
            .write_style(env_logger::WriteStyle::Always);
    }
    logger.init();

    match run(env_path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(env_path: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    match &env_path {
        Some(path) => info!("Loaded settings from {}", path.display()),
        None => warn!("No .env file found; using environment variables only."),
    }

    let mut instance = SingleInstance::new(INSTANCE_NAME)?;

    if !instance.is_single() {
        info!("Rich Presence is already running. Exiting.");
        return Ok(());
    }

    let app_id = setting("DISCORD_APP_ID", DEFAULT_APP_ID)
        .ok_or("DISCORD_APP_ID is not set (in .env, the environment, or at build time)")?;
    let socket = setting("MPV_SOCKET", DEFAULT_MPV_SOCKET)
        .ok_or("MPV_SOCKET is not set (in .env, the environment, or at build time)")?;

    let running = Arc::new(AtomicBool::new(true));
    let shutdown_flag = Arc::clone(&running);

    ctrlc::set_handler(move || {
        info!("Shutdown signal received. Shutting down...");
        shutdown_flag.store(false, Ordering::SeqCst);
    })?;

    parent_watch::exit_when_parent_exits(Arc::clone(&running));

    let (events, inbox) = mpsc::channel();

    let lookup_events = events.clone();
    let lookups = Arr::from_env().spawn_worker(move |path, result| {
        let _ = lookup_events.send(Event::Lookup(path, result));
    });

    mpv::spawn_watcher(socket, move |update| {
        let _ = events.send(Event::Mpv(update));
    });

    let mut discord = Discord::new(app_id);
    let mut tracker = Tracker::new();
    let mut last_shown: Option<Shown> = None;
    let mut mpv_denied = false;
    let mut tried_elevating = false;

    info!("Rich Presence {VERSION} started. Press Ctrl+C to exit.");

    while running.load(Ordering::SeqCst) {
        match inbox.recv_timeout(TICK) {
            Ok(Event::Mpv(Update::Playback(playback))) => {
                if let Some(path) = tracker.on_playback(playback, unix_now()) {
                    debug!("Requesting lookup for {path:?}");
                    lookups.send(path)?;
                }
            }
            Ok(Event::Mpv(Update::AccessDenied)) => mpv_denied = true,
            Ok(Event::Lookup(path, result)) => tracker.on_lookup(&path, result, Instant::now()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if let Some(path) = tracker.due_retry(Instant::now()) {
            debug!("Retrying lookup for {path:?}");
            lookups.send(path)?;
        }

        if discord.reconnect() {
            // A fresh connection has no activity; resend.
            last_shown = None;
        }

        if !tried_elevating && (mpv_denied || discord.access_denied()) {
            // Ask only once, even if declined.
            tried_elevating = true;
            discord.shutdown();

            // Released so the elevated copy can claim it.
            drop(instance);
            if elevate::run_elevated(&running) {
                return Ok(());
            }

            instance = SingleInstance::new(INSTANCE_NAME)?;
            if !instance.is_single() {
                info!("Rich Presence is already running. Exiting.");
                return Ok(());
            }
        }

        apply(&mut discord, tracker.desired(), &mut last_shown);
    }

    info!("Cleaning up Discord Rich Presence...");

    discord.shutdown();

    info!("Shutdown complete.");

    Ok(())
}
