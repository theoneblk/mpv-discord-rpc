//! Relaunches the daemon as administrator (Windows) or root (Linux).
//!
//! When Discord or mpv runs elevated, its IPC pipe denies access to non-elevated
//! processes, so the daemon needs elevation too. Otherwise it does not.
//!
//! On Windows the elevated copy has no visible console, so it sends its log over
//! a pipe to the original process, which prints it. On Linux it inherits stderr.

use std::io::Write;
use std::sync::atomic::AtomicBool;

/// Argument marking the relaunched copy; its value names the log pipe. Also
/// ensures a relaunch that somehow did not elevate cannot prompt forever.
#[cfg(windows)]
const RELAUNCHED: &str = "--elevated=";

#[cfg(windows)]
fn relaunched_pipe() -> Option<String> {
    std::env::args().find_map(|arg| arg.strip_prefix(RELAUNCHED).map(str::to_string))
}

/// In the elevated copy, the pipe to log to. `None` means log as usual.
#[cfg(windows)]
pub fn log_pipe() -> Option<Box<dyn Write + Send>> {
    use interprocess::local_socket::{GenericNamespaced, Stream, prelude::*};

    let name = relaunched_pipe()?.to_ns_name::<GenericNamespaced>().ok()?;
    Some(Box::new(Stream::connect(name).ok()?))
}

/// Prints everything the elevated copy logs to `pipe`. The returned channel
/// closes once the copy has disconnected and all its output is printed.
#[cfg(windows)]
fn relay_log(pipe: &str) -> std::io::Result<std::sync::mpsc::Receiver<()>> {
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, prelude::*};

    let listener = ListenerOptions::new()
        .name(pipe.to_ns_name::<GenericNamespaced>()?)
        .create_sync()?;
    let (done, finished) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        let _done: std::sync::mpsc::Sender<()> = done;
        if let Ok(mut stream) = listener.accept() {
            let _ = std::io::copy(&mut stream, &mut std::io::stderr());
        }
    });

    Ok(finished)
}

/// Asks for elevation through UAC. Returns true if an elevated copy ran in our
/// place, in which case the caller should exit. Returns false if this process
/// should do the work itself: already elevated, or the prompt was declined.
///
/// This process stays alive while the elevated copy runs: UAC makes it the
/// copy's parent, so clearing `running` ends this process, which ends the copy.
#[cfg(windows)]
pub fn run_elevated(running: &AtomicBool) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::Ordering;

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows_sys::w;

    if is_elevated() || relaunched_pipe().is_some() {
        return false;
    }

    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(e) => {
            log::warn!("Could not locate own executable ({e}); continuing without elevation.");
            return false;
        }
    };
    let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let pipe = format!("mpv-discord-rpc-log-{}", std::process::id());
    let args: Vec<u16> = format!("{RELAUNCHED}{pipe}")
        .encode_utf16()
        .chain([0])
        .collect();

    let log_finished = relay_log(&pipe)
        .inspect_err(|e| log::warn!("Logs of the elevated process will not be shown: {e}"))
        .ok();

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: exe.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };

    // SAFETY: `info` is fully initialised and its strings outlive the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        log::warn!(
            "Continuing without elevation ({}). Rich Presence will not work while Discord or mpv runs as administrator.",
            std::io::Error::last_os_error()
        );
        return false;
    }

    log::info!("Running elevated in a separate process.");

    // SAFETY: SEE_MASK_NOCLOSEPROCESS gives us ownership of `hProcess`.
    unsafe {
        while running.load(Ordering::SeqCst)
            && WaitForSingleObject(info.hProcess, 500) == WAIT_TIMEOUT
        {}
        CloseHandle(info.hProcess);
    }

    // Let the copy's last messages, such as a startup error, get printed.
    if let Some(finished) = log_finished {
        let _ = finished.recv_timeout(std::time::Duration::from_secs(1));
    }

    true
}

#[cfg(windows)]
fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = std::ptr::null_mut();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;

    // SAFETY: the out-pointers are valid, and `size` matches `elevation`.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            size,
            &mut size,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn log_pipe() -> Option<Box<dyn Write + Send>> {
    None
}

/// Argument marking the relaunched copy. Also ensures a relaunch that somehow
/// did not elevate cannot prompt forever.
#[cfg(target_os = "linux")]
const RELAUNCHED: &str = "--elevated";

/// Whether this process is the copy started by [`run_elevated`]. Its stdin
/// closes when the original process wants it to exit.
#[cfg(target_os = "linux")]
pub fn is_relaunched() -> bool {
    std::env::args().any(|arg| arg == RELAUNCHED)
}

/// Asks for root through polkit. Returns true if an elevated copy ran in our
/// place, in which case the caller should exit. Returns false if this process
/// should do the work itself: already root, or the prompt was declined.
///
/// Clearing `running` ends this process, which ends the copy.
#[cfg(target_os = "linux")]
pub fn run_elevated(running: &AtomicBool) -> bool {
    use crate::modules::discord::SOCKET_DIR_VARS;

    use std::process::{Command, Stdio};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 || is_relaunched() {
        return false;
    }

    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(e) => {
            log::warn!("Could not locate own executable ({e}); continuing without elevation.");
            return false;
        }
    };

    // pkexec clears the environment, but the copy must find the same Discord.
    let mut command = Command::new("pkexec");
    command.arg("/usr/bin/env");
    for name in SOCKET_DIR_VARS {
        if let Some(value) = std::env::var_os(name) {
            let mut assignment = std::ffi::OsString::from(format!("{name}="));
            assignment.push(value);
            command.arg(assignment);
        }
    }
    command.arg(exe).arg(RELAUNCHED).stdin(Stdio::piped());

    let declined = |reason: &dyn std::fmt::Display| {
        log::warn!(
            "Continuing without elevation ({reason}). Rich Presence will not work while Discord or mpv runs as root."
        );
        false
    };

    log::info!("Asking to run as root in a separate process.");
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return declined(&format_args!("pkexec: {e}")),
    };

    while running.load(Ordering::SeqCst) {
        match child.try_wait() {
            // pkexec's own codes for a dismissed prompt and a failed authorization.
            Ok(Some(status)) if matches!(status.code(), Some(126 | 127)) => {
                return declined(&"not authorized");
            }
            Ok(Some(_)) => return true,
            Ok(None) => std::thread::sleep(Duration::from_millis(500)),
            Err(e) => return declined(&e),
        }
    }

    // Tells the copy to exit. If the prompt is still open, killing pkexec closes
    // it; once authorized it is root's and this has no effect.
    drop(child.stdin.take());
    let _ = child.kill();

    true
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn run_elevated(_running: &AtomicBool) -> bool {
    false
}
