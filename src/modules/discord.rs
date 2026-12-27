use discord_rich_presence::{DiscordIpc, DiscordIpcClient, activity};

use log::{debug, error, info, warn};

use std::time::{Duration, Instant};

const RETRY_INITIAL: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);

/// Variables naming the directories searched for Discord's socket, in order.
#[cfg(target_os = "linux")]
pub const SOCKET_DIR_VARS: [&str; 4] = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"];

pub struct Discord {
    app_id: String,
    client: Option<DiscordIpcClient>,
    retry_delay: Duration,
    next_attempt: Instant,
    access_denied: bool,
}

impl Discord {
    pub fn new(app_id: String) -> Self {
        Self {
            app_id,
            client: None,
            retry_delay: RETRY_INITIAL,
            next_attempt: Instant::now(),
            access_denied: false,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    /// Whether the last connection attempt failed because Discord runs elevated
    /// and this process does not.
    pub fn access_denied(&self) -> bool {
        self.access_denied
    }

    /// Attempts a (rate-limited) connection if disconnected.
    /// Returns true only when a new connection was just established.
    pub fn reconnect(&mut self) -> bool {
        if self.client.is_some() || Instant::now() < self.next_attempt {
            return false;
        }

        let mut client = DiscordIpcClient::new(&self.app_id);
        match client.connect() {
            Ok(()) => {
                info!("Connected to Discord.");
                self.client = Some(client);
                self.access_denied = false;
                self.retry_delay = RETRY_INITIAL;
                true
            }
            Err(e) => {
                debug!(
                    "Discord still unavailable ({e}); retrying in {:?}",
                    self.retry_delay
                );
                self.access_denied = pipe_access_denied();
                self.schedule_retry();
                false
            }
        }
    }

    fn schedule_retry(&mut self) {
        self.next_attempt = Instant::now() + self.retry_delay;
        self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
    }

    fn disconnect(&mut self, reason: &dyn std::fmt::Display) {
        warn!("Lost Discord connection: {reason}");
        if let Some(mut c) = self.client.take() {
            let _ = c.close();
        }
        self.retry_delay = RETRY_INITIAL;
        self.schedule_retry();
    }

    /// Returns true if the activity was sent.
    pub fn set_activity(&mut self, presence: activity::Activity) -> bool {
        let Some(client) = self.client.as_mut() else {
            return false;
        };

        match client.set_activity(presence) {
            Ok(()) => true,
            Err(e) => {
                error!("Failed to update Discord activity: {e}");
                self.disconnect(&e);
                false
            }
        }
    }

    pub fn clear_activity(&mut self) {
        let Some(client) = self.client.as_mut() else {
            return;
        };

        match client.clear_activity() {
            Ok(()) => {}
            Err(e) => self.disconnect(&e),
        }
    }

    pub fn shutdown(&mut self) {
        let Some(mut client) = self.client.take() else {
            return;
        };

        if let Err(error) = client.clear_activity() {
            debug!("Failed to clear activity: {error}");
        }

        if let Err(error) = client.close() {
            debug!("Failed to close Discord RPC: {error}");
        }
    }
}

/// `DiscordIpcClient` does not report why it failed to connect, so look for a
/// pipe that exists but refuses us.
#[cfg(windows)]
fn pipe_access_denied() -> bool {
    use std::fs::OpenOptions;
    use std::io::ErrorKind;

    (0..10).any(|i| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\discord-ipc-{i}"))
            .is_err_and(|e| e.kind() == ErrorKind::PermissionDenied)
    })
}

/// `DiscordIpcClient` does not report why it failed to connect, so check
/// whether the socket it found refuses us.
#[cfg(target_os = "linux")]
fn pipe_access_denied() -> bool {
    use std::io::ErrorKind;
    use std::os::unix::net::UnixStream;
    use std::path::Path;

    SOCKET_DIR_VARS
        .iter()
        .filter_map(std::env::var_os)
        .flat_map(|dir| (0..10).map(move |i| Path::new(&dir).join(format!("discord-ipc-{i}"))))
        .find(|socket| socket.exists())
        .is_some_and(|socket| {
            UnixStream::connect(socket).is_err_and(|e| e.kind() == ErrorKind::PermissionDenied)
        })
}

#[cfg(not(any(windows, target_os = "linux")))]
fn pipe_access_denied() -> bool {
    false
}
