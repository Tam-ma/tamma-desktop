//! Live bridge between the desktop host and a running `tammad`.
//!
//! - On startup the host resolves `TAMMA_HOME` → `daemon.pid` / `daemon.sock`,
//!   dials, and negotiates (`daemon.hello`). Only a successful handshake marks
//!   the desktop as connected.
//! - Once the UI's single listener is registered it calls `daemon_attach`; the
//!   host hydrates through bounded `events.replay` pages, opens one
//!   `events.subscribe`, and forwards every committed event onto the single
//!   multiplexed [`EVENT_CHANNEL`] as `tammad.*` kinds.
//! - Daemon-backed UI commands are narrow and typed: each one builds exactly
//!   one validated DCB event and submits it with a fresh UUIDv7 `command_id`.
//!   There is no generic passthrough.

use crate::daemon_client::{
    self, ClientError, DaemonClient, Endpoint, EndpointSource, NewEvent, Notification, Tag,
};
use crate::daemon_service;
use crate::ipc::{self, BridgeState, CommandError, EVENT_CHANNEL};
use crate::lifecycle::LifecycleEvent;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio::sync::{mpsc, Mutex};

/// How long a startup/reconnect attempt may take before we report "not running".
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long to wait for a newly auto-started `tammad` to publish its endpoint and accept `daemon.hello`.
pub const AUTOSPAWN_WAIT: Duration = Duration::from_secs(5);
/// Interval between connect probes while waiting for an auto-started `tammad`.
const AUTOSPAWN_POLL: Duration = Duration::from_millis(150);
/// How long Quit may spend stopping the service before the app exits anyway. The service the
/// app launched stops by itself once the app is gone (`tammad::parent_watch`).
pub const QUIT_BUDGET: Duration = Duration::from_secs(16);
/// How long Quit waits for the service to say how much work is running.
const ACTIVITY_TIMEOUT: Duration = Duration::from_secs(5);
/// Waits before each automatic restart after this app's service is lost: the first, the second,
/// and every later one within [`RESTART_WINDOW`].
const RESTART_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];
/// How far back automatic restarts count toward [`RESTART_LIMIT`].
const RESTART_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Automatic restarts allowed within [`RESTART_WINDOW`]; after that Tamma stays stopped until
/// the person restarts it.
const RESTART_LIMIT: usize = 3;
/// Environment variable naming the parent-death pipe's read end in the service
/// (`tammad::parent_pipe::DESKTOP_PIPE_ENV`).
#[cfg(unix)]
const PARENT_PIPE_ENV: &str = "TAMMA_DESKTOP_PIPE_FD";
/// Upper bound on events hydrated into the UI on attach (older history pages
/// in on demand; the renderer caps its own projections too).
pub const HYDRATE_CAP: u64 = 5_000;

// ---------------------------------------------------------------------------
// Wire shapes for the UI
// ---------------------------------------------------------------------------

/// Stable codes for why Tamma could not start or stay connected. The UI shows
/// the code with its own catalog text, never the raw message (which can carry
/// paths or tool output).
pub mod start_code {
    /// `TAMMA_HOME` is set but is not an absolute path.
    pub const BAD_HOME: &str = "START.BAD_HOME";
    /// The bundled service binary is not in the installation.
    pub const MISSING_PART: &str = "START.MISSING_PART";
    /// The operating system refused to launch the service.
    pub const LAUNCH_FAILED: &str = "START.LAUNCH_FAILED";
    /// The service was launched but never answered in time.
    pub const TIMEOUT: &str = "START.TIMEOUT";
    /// Nothing is running and starting one automatically is turned off.
    pub const NOT_RUNNING: &str = "START.NOT_RUNNING";
    /// The service answered but refused this app's connection.
    pub const REFUSED: &str = "START.REFUSED";
    /// Any other failure to connect.
    pub const CONNECT_FAILED: &str = "START.CONNECT_FAILED";
    /// A working connection ended.
    pub const CONNECTION_LOST: &str = "START.CONNECTION_LOST";
    /// A restart stopped the service but could not bring it back.
    pub const RESTART_FAILED: &str = "START.RESTART_FAILED";
    /// The service exited at once because the OS refused it a folder
    /// (macOS privacy permission, EPERM / EACCES).
    pub const FOLDER_ACCESS: &str = "START.FOLDER_ACCESS";
    /// Another version of the background service is running for this home with active or waiting
    /// work; Tamma will not attach silently or cancel those runs.
    pub const OLD_SERVICE_BUSY: &str = "START.OLD_SERVICE_BUSY";
    /// Another version of the background service is running for this home and could not be
    /// stopped automatically (or does not support activity/shutdown checks).
    pub const OLD_SERVICE_MANUAL: &str = "START.OLD_SERVICE_MANUAL";
    /// The service exited at once for a reason Tamma can't name.
    pub const UNKNOWN: &str = "START.UNKNOWN";
    /// The service kept stopping: automatic restarts reached their limit and Tamma waits for
    /// the person to start it again.
    pub const STOPPED: &str = "START.STOPPED";
}

/// How much of the service's stderr is kept while it starts (the tail).
const STDERR_TAIL_BYTES: usize = 8 * 1024;

/// The last [`STDERR_TAIL_BYTES`] the service wrote to stderr. Only read to
/// classify an early exit: never shown, logged or sent to the UI.
#[derive(Debug, Clone, Default)]
pub(crate) struct StderrTail(Arc<std::sync::Mutex<Vec<u8>>>);

impl StderrTail {
    /// Drain `pipe` on its own thread for the life of the process, keeping
    /// only the tail, so the service never blocks on a full pipe.
    fn drain(pipe: impl std::io::Read + Send + 'static) -> Self {
        let tail = StderrTail::default();
        let buf = tail.0.clone();
        let mut pipe = pipe;
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let Ok(mut b) = buf.lock() else { break };
                b.extend_from_slice(&chunk[..n]);
                if b.len() > STDERR_TAIL_BYTES {
                    let cut = b.len() - STDERR_TAIL_BYTES;
                    b.drain(..cut);
                }
            }
        });
        tail
    }

    fn text(&self) -> String {
        self.0
            .lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }
}

/// The service exited before it accepted a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EarlyExit {
    /// Exit code, `None` when a signal ended it.
    pub status: Option<i32>,
    pub stderr: String,
}

/// Whether `child` has already exited; waits briefly for its stderr to drain.
fn early_exit(child: &mut std::process::Child, tail: &StderrTail) -> Option<EarlyExit> {
    let status = child.try_wait().ok().flatten()?;
    // The pipe closes with the process; give the reader a moment to finish.
    std::thread::sleep(Duration::from_millis(50));
    Some(EarlyExit {
        status: status.code(),
        stderr: tail.text(),
    })
}

/// A classified early exit: the code, a detail that never carries stderr or
/// the folder, and the configured folder the OS refused (for the on-screen
/// message only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EarlyExitFailure {
    pub code: &'static str,
    pub detail: String,
    pub folder: Option<PathBuf>,
}

/// Classify an early exit. A refused folder is named only when it is the data
/// folder Tamma configured (`root`) and the service's message mentions it;
/// stderr text itself never leaves this function.
pub(crate) fn classify_early_exit(exit: &EarlyExit, root: &std::path::Path) -> EarlyExitFailure {
    let lower = exit.stderr.to_ascii_lowercase();
    let refused = [
        "operation not permitted",
        "permission denied",
        "eperm",
        "eacces",
        "(os error 1)",
        "(os error 13)",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    let status = exit
        .status
        .map_or_else(|| "a signal".to_owned(), |c| format!("exit code {c}"));
    if refused {
        let root_text = root.display().to_string();
        let folder =
            (!root_text.is_empty() && exit.stderr.contains(&root_text)).then(|| root.to_path_buf());
        return EarlyExitFailure {
            code: start_code::FOLDER_ACCESS,
            detail: format!(
                "Tamma stopped right after starting: a folder was not accessible ({status})"
            ),
            folder,
        };
    }
    EarlyExitFailure {
        code: start_code::UNKNOWN,
        detail: format!("Tamma stopped right after starting ({status})"),
        folder: None,
    }
}

/// Why `spawn_tammad` could not launch the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpawnError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Classify a failed connect attempt, given whether this app owns a service
/// that is still starting: launched by this attempt, or by an earlier one and
/// still alive (a Retry after a timeout must say "timed out" again, not "not
/// running").
pub(crate) fn connect_failure_code(
    spawn: Option<&SpawnError>,
    spawned_now: bool,
    owned_child_alive: bool,
    error: &ClientError,
) -> &'static str {
    start_failure_code(spawn, spawned_now || owned_child_alive, error)
}

/// Classify a failed connect attempt. `spawn` is the launch failure, if any;
/// `spawned` is true when an owned service is starting.
pub(crate) fn start_failure_code(
    spawn: Option<&SpawnError>,
    spawned: bool,
    error: &ClientError,
) -> &'static str {
    if let Some(se) = spawn {
        return se.code;
    }
    match error {
        ClientError::Rpc(_) | ClientError::Endpoint(_) => start_code::REFUSED,
        ClientError::Io(io)
            if !spawned
                && matches!(
                    io.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
        {
            start_code::NOT_RUNNING
        }
        _ if spawned => start_code::TIMEOUT,
        ClientError::Timeout => start_code::TIMEOUT,
        _ => start_code::CONNECT_FAILED,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub name: String,
    pub version: String,
    pub protocol: String,
    pub store_id: String,
    #[serde(serialize_with = "daemon_client::ser_seq")]
    pub head: u64,
    pub endpoint_source: EndpointSource,
    pub pid: Option<u32>,
    pub features: Vec<String>,
    pub user_session_verified: bool,
}

/// Outcome of `daemon_restart`: either active work needs user confirmation first, or
/// the daemon was gracefully stopped and relaunched owned by Tamma Desktop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RestartOutcome {
    #[serde(rename_all = "camelCase")]
    NeedsConfirm {
        active_count: i64,
    },
    Restarted {
        daemon: DaemonInfo,
    },
}

/// `tammad.*` events share the single channel with `shell.*` events.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind")]
pub enum BridgeEvent {
    #[serde(rename = "tammad.connection")]
    Connection {
        state: ConnectionState,
        #[serde(skip_serializing_if = "Option::is_none")]
        daemon: Option<DaemonInfo>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// A [`start_code`] when the connection ended or never started.
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<&'static str>,
    },
    /// Committed DCB events in seq order. `reset` replaces the UI's live
    /// projection (first hydration page, or after a daemon snapshot); `replay`
    /// is true on every page of a historical replay so page 2+ also suppresses
    /// transient toasts.
    #[serde(rename = "tammad.events", rename_all = "camelCase")]
    Events {
        events: Vec<Value>,
        #[serde(serialize_with = "daemon_client::ser_seq")]
        high_water: u64,
        reset: bool,
        replay: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Connected,
    Draining,
    Disconnected,
}

/// Honest command receipt: the UI reflects committed state only from events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub command_id: String,
    pub state: ReceiptState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptState {
    Committed,
    Denied,
    /// Sent, but the connection dropped before the daemon answered.
    Unknown,
}

pub fn emit_bridge<R: Runtime>(app: &AppHandle<R>, event: &BridgeEvent) {
    let _ = app.emit(EVENT_CHANNEL, event);
}

fn err(code: &str, message: impl Into<String>) -> CommandError {
    CommandError {
        code: code.to_owned(),
        message: message.into(),
        details: None,
    }
}

// ---------------------------------------------------------------------------
// Link state
// ---------------------------------------------------------------------------

/// Per-launch capability secret shared in memory between this Desktop host and the `tammad`
/// process it launched (delivered via stdin pipe, never via env var, argv, or disk).
#[derive(Clone)]
struct UserSessionSecret(String);

impl std::fmt::Debug for UserSessionSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserSessionSecret(<redacted>)")
    }
}

impl UserSessionSecret {
    fn generate() -> Self {
        UserSessionSecret(format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

/// When to restart a service this app launched after it is lost: after [`RESTART_DELAYS`], at
/// most [`RESTART_LIMIT`] times within [`RESTART_WINDOW`].
#[derive(Debug, Default)]
pub(crate) struct RestartPolicy {
    /// When each automatic restart within the window was planned.
    recent: std::collections::VecDeque<std::time::Instant>,
}

impl RestartPolicy {
    /// The wait before the next automatic restart, recording it; `None` once the limit is reached.
    pub(crate) fn next(&mut self, now: std::time::Instant) -> Option<Duration> {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= RESTART_WINDOW)
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= RESTART_LIMIT {
            return None;
        }
        let delay = RESTART_DELAYS[self.recent.len().min(RESTART_DELAYS.len() - 1)];
        self.recent.push_back(now);
        Some(delay)
    }

    /// The person started Tamma again: automatic restarts count from zero.
    pub(crate) fn reset(&mut self) {
        self.recent.clear();
    }
}

/// What to do after this app's service is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartPlan {
    /// Not now: quitting, already connected, or a restart is already planned.
    Skip,
    /// Start it again after this wait.
    After(Duration),
    /// Too many restarts: stay stopped until the person starts it.
    Stop,
}

#[derive(Debug, Default)]
struct Inner {
    client: Option<Arc<DaemonClient>>,
    notes: Option<mpsc::Receiver<Notification>>,
    endpoint: Option<Endpoint>,
    endpoint_display: Option<String>,
    last_error: Option<String>,
    /// The [`start_code`] for `last_error`.
    last_error_code: Option<&'static str>,
    /// For `START.FOLDER_ACCESS` only: the configured folder that was refused,
    /// for the on-screen message. Never in events, logs or `last_error`.
    last_error_folder: Option<String>,
    exiting: bool,
    restarting: bool,
    restart_policy: RestartPolicy,
    child: Option<std::process::Child>,
    /// Kept with `child` for as long as this app runs (see [`ParentLink`]).
    parent_link: ParentLink,
    owned_instance: Option<String>,
    publication: Option<(PathBuf, Vec<u8>)>,
    user_session_secret: Option<UserSessionSecret>,
}

/// Where the link stands, without starting anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkPhase {
    Connected,
    /// Connecting now, or an automatic restart is planned.
    Starting,
    Disconnected,
    /// Automatic restarts reached their limit ([`start_code::STOPPED`]).
    Stopped,
}

/// Snapshot of the link for `daemon_status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStatus {
    pub connected: bool,
    pub phase: LinkPhase,
    pub endpoint: String,
    pub endpoint_present: bool,
    pub reason: Option<String>,
    /// A [`start_code`] whenever `reason` is set.
    pub error_code: Option<&'static str>,
    /// The refused folder, for `START.FOLDER_ACCESS` only.
    pub error_folder: Option<String>,
    pub daemon: Option<DaemonInfo>,
}

#[derive(Debug, Default)]
pub struct DaemonLink {
    inner: Mutex<Inner>,
    /// Serializes connection attempts so startup and the first `daemon_status`
    /// share one dial instead of racing two.
    connecting: Mutex<()>,
    /// An update is being installed ([`Self::install_when_ready`]): Quit waits for it instead of
    /// exiting midway.
    installing: std::sync::atomic::AtomicBool,
    /// A connection attempt is running ([`Self::connect_locked`]).
    dialing: std::sync::atomic::AtomicBool,
    /// Quit was asked for and the person has not cancelled it (the quit prompt may be open).
    /// No automatic restart happens meanwhile.
    quit_requested: std::sync::atomic::AtomicBool,
    /// A quit prompt is pending, so another quit request counts as confirmation.
    quit_prompt_open: std::sync::atomic::AtomicBool,
    /// The app decided to exit: nothing starts the service again.
    exit_decided: std::sync::atomic::AtomicBool,
    /// Planned automatic restarts. Never held across an `.await`, so Quit never waits on it.
    recovery: std::sync::Mutex<Recovery>,
    /// Wakes a waiting automatic restart so it can see it was dropped.
    restart_cancel: tokio::sync::Notify,
    #[cfg(test)]
    seam: TestSeam,
}

/// The automatic-restart generation and whether a restart of it is planned, changed together.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Recovery {
    /// Bumped whenever the person (Retry, Reconnect, Restart) or Quit takes over: a planned
    /// automatic restart from an earlier generation is dropped.
    generation: u64,
    /// An automatic restart of `generation` is planned or running ([`DaemonLink::recover`]).
    pending: bool,
}

/// Lets tests point the link at a temporary data folder and a fake service, never the
/// person's own.
#[cfg(test)]
#[derive(Debug, Default)]
struct TestSeam {
    root: Option<PathBuf>,
    /// A fake `tammad`; automatic starts are off without one.
    tammad: Option<PathBuf>,
    /// Stands in for [`TERMINATE_GRACE`].
    terminate_grace: Option<Duration>,
    /// Stands in for [`daemon_service::ATTACH_BUDGET`] when Restart waits for the state lock.
    lock_wait: Option<Duration>,
    startup_wait: Option<Duration>,
}

/// Raises a flag for as long as it lives.
struct Raised<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> Raised<'a> {
    fn start(flag: &'a std::sync::atomic::AtomicBool) -> Self {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        Raised(flag)
    }
}

impl Drop for Raised<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

pub(crate) fn user_home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Returns whether `path` is a regular executable file that can be launched as `tammad`.
fn is_executable_binary(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
            && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    }
    #[cfg(windows)]
    {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

/// Returns whether a bundled entry in the desktop executable's directory is a launchable
/// `tammad-<triple>` sidecar binary (skipping build/debug metadata such as `tammad-*.d`).
fn is_bundled_sidecar(path: &std::path::Path) -> bool {
    if !is_executable_binary(path) {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    if !stem.strip_prefix("tammad-").is_some_and(|t| !t.is_empty()) {
        return false;
    }
    // On Windows, `is_executable_binary` already requires a `.exe` extension.
    // On Unix, bundled sidecars have no extension (`tammad-<target-triple>`), so any
    // extension (such as Cargo's `.d` dep-info metadata) is not a sidecar binary.
    cfg!(windows) || path.extension().is_none()
}

fn find_tammad_in(
    bundle_dir: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "tammad.exe"
    } else {
        "tammad"
    };

    if let Some(dir) = bundle_dir {
        let direct = dir.join(exe_name);
        if is_executable_binary(&direct) {
            return Some(direct);
        }
        // Also check sidecar target-triple naming (e.g. `tammad-x86_64-pc-windows-msvc.exe`).
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if is_bundled_sidecar(&path) {
                    return Some(path);
                }
            }
        }
    }

    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join(exe_name);
            if is_executable_binary(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Locate the bundled `tammad` sidecar (next to the desktop executable) or fall
/// back to `tammad` on `PATH`.
pub(crate) fn find_tammad_binary() -> Option<PathBuf> {
    let current = std::env::current_exe().ok();
    let bundle_dir = current.as_deref().and_then(std::path::Path::parent);
    let path_var = std::env::var_os("PATH");
    find_tammad_in(bundle_dir, path_var.as_deref())
}

/// Spawn `tammad` detached against `root` (with no console window on Windows).
/// Authorizes the current desktop executable for native consent and delivers a per-launch
/// user-session capability secret over a private stdin pipe (never in any env var or argv).
fn spawn_tammad(
    root: &std::path::Path,
    secret: &UserSessionSecret,
) -> Result<(std::process::Child, StderrTail, ParentLink), SpawnError> {
    let bin = find_tammad_binary().ok_or_else(|| SpawnError {
        code: start_code::MISSING_PART,
        message: "A part of Tamma is missing from this installation. Reinstalling should fix it"
            .to_owned(),
    })?;
    spawn_tammad_bin(&bin, root, secret)
}

/// Held for as long as this app runs. On Unix it is the write end of the parent-death pipe whose
/// read end the service it launched watches: the kernel closes it when the app exits, however it
/// exits (crash and force quit included), and the service then stops (`tammad::parent_watch`).
#[derive(Debug, Default)]
pub(crate) struct ParentLink {
    #[cfg(unix)]
    _write: Option<std::os::fd::OwnedFd>,
}

/// A pipe with both ends close-on-exec, so nothing else this app starts inherits either; the
/// service's launch clears the flag on the read end in the child only. Linux creates it that way
/// atomically (`pipe2`). macOS has no `pipe2`: the flag is set right after `pipe`, and a process
/// another thread starts in between could keep the write end open. The app's spawners share no
/// lock to prevent that; the service's pid watch still sees this app exit.
#[cfg(unix)]
fn parent_death_pipe() -> std::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{FromRawFd as _, OwnedFd};
    let mut fds: [libc::c_int; 2] = [-1; 2];
    // SAFETY: `pipe`/`pipe2` write two descriptors into this array, which we own.
    #[cfg(target_os = "linux")]
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(target_os = "linux"))]
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created by `pipe` and are owned by nothing else.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(not(target_os = "linux"))]
    for fd in [&read, &write] {
        use std::os::fd::AsRawFd as _;
        // SAFETY: only sets the close-on-exec flag of a descriptor we own.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok((read, write))
}

/// Unix: hands `cmd` the read end of a fresh parent-death pipe. Returns `(read, write)`: the
/// caller closes `read` once the child is spawned and keeps `write`. `None` (the service then
/// watches the app's pid only) if no pipe can be made.
#[cfg(unix)]
fn pass_parent_pipe(
    cmd: &mut tamma_core::process::Cmd,
) -> Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::AsRawFd as _;
    let (read, write) = match parent_death_pipe() {
        Ok(ends) => ends,
        Err(e) => {
            eprintln!("Tamma: no parent pipe for the background service ({e})");
            return None;
        }
    };
    let fd = read.as_raw_fd();
    // Standard streams are replaced in the child before this runs; never pass one of them.
    if fd <= 2 {
        return None;
    }
    cmd.env(PARENT_PIPE_ENV, fd.to_string());
    Some((read, write))
}

/// Unix: keeps `fd` (the pipe's read end) open across the child's `exec`. Called inside
/// `Cmd::spawn_std`, which has already recorded the run.
#[cfg(unix)]
#[allow(clippy::disallowed_types)]
fn keep_open_in_child(cmd: &mut std::process::Command, fd: std::os::fd::RawFd) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: runs in the forked child before exec and only calls `fcntl`, which is
    // async-signal-safe. The caller keeps the descriptor open in this process until after the
    // spawn.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(target_os = "macos")]
fn darwin_user_temp_dir() -> Option<std::path::PathBuf> {
    use std::ffi::{c_char, OsString};
    use std::os::unix::ffi::OsStringExt;

    const MAX_CONFSTR_BYTES: usize = 4096;
    // SAFETY: `confstr` with a null pointer and length 0 queries the required buffer size.
    let needed = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if needed <= 1 || needed > MAX_CONFSTR_BYTES {
        return None;
    }
    let mut buf = vec![0u8; needed];
    // SAFETY: `buf` is valid writable memory of length `buf.len()` bytes.
    let written = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
        )
    };
    if written <= 1 || written > buf.len() {
        return None;
    }
    let end = buf[..written]
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(written);
    if end == 0 {
        return None;
    }
    buf.truncate(end);
    let path = std::path::PathBuf::from(OsString::from_vec(buf));
    path.is_absolute().then_some(path)
}

#[cfg(target_os = "macos")]
fn scrub_macos_tcc_tmpdir(
    cmd: &mut tamma_core::process::Cmd,
    current_tmpdir: Option<&std::ffi::OsStr>,
    home: Option<&std::path::Path>,
    keep_tmpdir: Option<&std::ffi::OsStr>,
) -> Option<&'static str> {
    cmd.env_remove(tamma_core::paths::TMPDIR_REPLACED_SOURCE_ENV);
    if tamma_core::paths::keep_tmpdir_enabled(keep_tmpdir) {
        return None;
    }
    let raw = current_tmpdir.filter(|v| !v.is_empty())?;
    if !tamma_core::paths::is_macos_tcc_protected_tmpdir(std::path::Path::new(raw), home) {
        return None;
    }
    let (source, replacement) = match darwin_user_temp_dir()
        .filter(|p| !tamma_core::paths::is_macos_tcc_protected_tmpdir(p, home))
    {
        Some(dir) => ("darwin_user_temp_dir", dir),
        None => ("system_tmp", std::path::PathBuf::from("/tmp")),
    };
    cmd.env("TMPDIR", replacement);
    cmd.env(tamma_core::paths::TMPDIR_REPLACED_SOURCE_ENV, source);
    Some(source)
}

fn spawn_tammad_bin(
    bin: &std::path::Path,
    root: &std::path::Path,
    secret: &UserSessionSecret,
) -> Result<(std::process::Child, StderrTail, ParentLink), SpawnError> {
    let _ = std::fs::create_dir_all(root);

    let mut cmd = tamma_core::process::Cmd::new(bin);
    cmd.arg("run")
        .arg("--desktop-child")
        .arg("--user-session-stdin")
        .arg("--home")
        .arg(root);
    if let Ok(exe) = std::env::current_exe() {
        cmd.arg("--consent-executable").arg(exe);
    }
    // "Normal sign-in" is each tool's default folder, however Tamma itself was launched.
    crate::account_env::scrub(&mut cmd);
    // Keep the child service off macOS TCC-protected `TMPDIR` locations (e.g. `/Volumes/...`),
    // where app-attributed syscalls block indefinitely inside `sandboxd` waiting for TCC approval.
    // Users who have granted TCC access and want to keep an external `TMPDIR` can opt out with
    // `TAMMA_KEEP_TMPDIR=1`.
    #[cfg(target_os = "macos")]
    {
        let current_tmpdir = std::env::var_os("TMPDIR");
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let keep_tmpdir = std::env::var_os(tamma_core::paths::KEEP_TMPDIR_ENV);
        if let Some(source) = scrub_macos_tcc_tmpdir(
            &mut cmd,
            current_tmpdir.as_deref(),
            home.as_deref(),
            keep_tmpdir.as_deref(),
        ) {
            eprintln!(
                "Tamma: replaced TCC-protected TMPDIR for the background service ({source}; set {}=1 to keep it)",
                tamma_core::paths::KEEP_TMPDIR_ENV
            );
        }
    }
    // Lets the service tell that this app is gone even if it exits while the service starts
    // (`tammad::parent_watch`). An older `tammad` ignores it.
    cmd.env("TAMMA_DESKTOP_PID", std::process::id().to_string());
    // When running under a test harness, ensure the spawned `tammad` child also stays off the
    // real OS login keychain so tests never trigger native keychain prompts.
    if tamma_core::os_keychain::is_test_harness() {
        cmd.env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1");
    }
    #[cfg(unix)]
    let pipe = pass_parent_pipe(&mut cmd);
    // Without a pipe of its own, the service must never adopt a descriptor this app inherited.
    #[cfg(unix)]
    if pipe.is_none() {
        cmd.env_remove(PARENT_PIPE_ENV);
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        // Kept (bounded) so an immediate exit can be explained; see `classify_early_exit`.
        .stderr(std::process::Stdio::piped());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    // The message never names the binary's path: it is shown as a detail.
    // An update may have just replaced the service binary.
    #[cfg(unix)]
    let kept = pipe.as_ref().map(|(read, _)| {
        use std::os::fd::AsRawFd as _;
        read.as_raw_fd()
    });
    let mut child = cmd
        .spawn_std(|c| {
            #[cfg(unix)]
            if let Some(fd) = kept {
                keep_open_in_child(c, fd);
            }
            tamma_core::spawn_retry::SpawnRetry::spawn_retrying(c)
        })
        .map_err(|e| SpawnError {
            code: start_code::LAUNCH_FAILED,
            message: format!("failed to start the Tamma service: {e}"),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        let _ = stdin.write_all(secret.as_str().as_bytes());
        let _ = stdin.write_all(b"\n");
        let _ = stdin.flush();
    }
    let tail = child
        .stderr
        .take()
        .map(StderrTail::drain)
        .unwrap_or_default();
    // Only the child holds the read end from here on.
    let link = ParentLink {
        #[cfg(unix)]
        _write: pipe.map(|(_read, write)| write),
    };
    Ok((child, tail, link))
}

/// How long a service asked to stop may take to exit before it is ended, and how long an ended
/// one may take to be reaped.
const TERMINATE_GRACE: Duration = Duration::from_secs(5);

/// Polls `child` until it has exited (`Some(true)`), `deadline` passes (`Some(false)`), or its
/// status can't be read (`None`). Never blocks in `wait`.
async fn exited_by(
    child: &mut std::process::Child,
    deadline: tokio::time::Instant,
) -> Option<bool> {
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Some(true),
            Err(_) => return None,
            Ok(None) if tokio::time::Instant::now() >= deadline => return Some(false),
            Ok(None) => tokio::time::sleep(AUTOSPAWN_POLL).await,
        }
    }
}

/// Ends a service this app launched but can't reach, which the caller just saw running
/// (`try_wait` gave `Ok(None)`): asks it to stop (SIGTERM on Unix), ends it after `grace`, and
/// waits at most `grace` more for it to be reaped. Returns whether it is proven gone; `false`
/// means it may still run.
async fn end_child(child: &mut std::process::Child, grace: Duration) -> bool {
    #[cfg(unix)]
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        if pid > 0 {
            // SAFETY: only signals our own child, which the caller saw still running and which
            // nothing but this `Child` reaps, so the pid can't have been reused.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            match exited_by(child, tokio::time::Instant::now() + grace).await {
                Some(true) => return true,
                None => return false,
                Some(false) => {}
            }
        }
    }
    if child.kill().is_err() {
        // Already gone, or it can't be ended: only its exit status can tell.
        return exited_by(child, tokio::time::Instant::now()).await == Some(true);
    }
    exited_by(child, tokio::time::Instant::now() + grace).await == Some(true)
}

fn info_for(client: &DaemonClient, endpoint: Option<&Endpoint>) -> Option<DaemonInfo> {
    let ack = client.ack()?;
    Some(DaemonInfo {
        name: ack.server.name,
        version: ack.server.version,
        protocol: format!("{}.{}", ack.protocol.major, ack.protocol.minor),
        store_id: ack.store_id,
        head: ack.head,
        endpoint_source: endpoint.map_or(EndpointSource::Default, |e| e.source),
        pid: endpoint.and_then(|e| e.pid),
        features: ack.capabilities.features,
        user_session_verified: ack.user_session_verified,
    })
}

fn owned_instance(
    root: &std::path::Path,
    status: &Value,
    child: Option<&mut std::process::Child>,
) -> Option<String> {
    let instance = status["instance_id"].as_str()?;
    let marker = root.join("desktop-service");
    if child.is_some_and(|c| {
        Some(u64::from(c.id())) == status["pid"].as_u64() && matches!(c.try_wait(), Ok(None))
    }) {
        if let Err(e) = std::fs::write(marker, instance) {
            eprintln!("Cannot record service ownership: {e}");
        }
        return Some(instance.to_owned());
    }
    (std::fs::read_to_string(marker).ok().as_deref() == Some(instance)).then(|| instance.to_owned())
}

impl DaemonLink {
    /// Whether an update is being installed right now.
    pub fn installing(&self) -> bool {
        self.installing.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub async fn client(&self) -> Option<Arc<DaemonClient>> {
        let g = self.inner.lock().await;
        g.client.clone().filter(|c| !c.is_closed())
    }

    async fn status(&self) -> LinkStatus {
        let g = self.inner.lock().await;
        let live = g.client.as_ref().filter(|c| !c.is_closed());
        let phase = if live.is_some() {
            LinkPhase::Connected
        } else if self.recovery().pending || self.dialing.load(std::sync::atomic::Ordering::SeqCst)
        {
            LinkPhase::Starting
        } else if g.last_error_code == Some(start_code::STOPPED) {
            LinkPhase::Stopped
        } else {
            LinkPhase::Disconnected
        };
        LinkStatus {
            connected: live.is_some(),
            phase,
            endpoint: g
                .endpoint_display
                .clone()
                .unwrap_or_else(|| "(unresolved)".into()),
            endpoint_present: g.endpoint.as_ref().is_some_and(|e| e.path.exists()),
            reason: if live.is_some() {
                None
            } else {
                g.last_error.clone()
            },
            error_code: if live.is_some() || g.last_error.is_none() {
                None
            } else {
                Some(g.last_error_code.unwrap_or(start_code::CONNECT_FAILED))
            },
            error_folder: if live.is_some() || g.last_error_code != Some(start_code::FOLDER_ACCESS)
            {
                None
            } else {
                g.last_error_folder.clone()
            },
            daemon: live.and_then(|c| info_for(c, g.endpoint.as_ref())),
        }
    }

    /// Where the link stands right now. Never dials or starts the service: the status bar's
    /// heartbeat uses this, so polling can never bring a stopped service back.
    pub async fn current(&self) -> LinkStatus {
        self.status().await
    }

    fn quit_blocked(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.quit_requested.load(Ordering::SeqCst) || self.exit_decided.load(Ordering::SeqCst)
    }

    /// The person closed the quit prompt without quitting (Cancel, Keep running in background,
    /// closing the window to the background) or acted in a way that means they are not quitting
    /// (Retry, Reconnect, Restart): automatic restarts may happen again. Never once the app
    /// decided to exit.
    pub fn quit_dismissed(&self) {
        self.quit_prompt_open
            .store(false, std::sync::atomic::Ordering::SeqCst);
        if !self.exit_decided() {
            self.quit_requested
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    pub(crate) fn quit_prompt_open(&self) -> bool {
        self.quit_prompt_open
            .load(std::sync::atomic::Ordering::SeqCst)
            && !self.exit_decided()
    }

    fn exit_decided(&self) -> bool {
        self.exit_decided.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Resolves once Quit was asked for or the exit decided.
    async fn until_quit(&self) {
        while !self.quit_blocked() {
            tokio::time::sleep(AUTOSPAWN_POLL).await;
        }
    }

    /// Drop any planned automatic restart: the person or Quit took over. Takes only the
    /// recovery lock, held briefly and never across an await, so Quit never waits on a
    /// connection attempt to do it.
    fn cancel_recovery(&self) {
        {
            let mut r = self.recovery_lock();
            r.generation = r.generation.wrapping_add(1);
            r.pending = false;
        }
        self.restart_cancel.notify_waiters();
    }

    fn recovery_lock(&self) -> std::sync::MutexGuard<'_, Recovery> {
        // Plain data: a panic elsewhere can't leave it half-changed.
        self.recovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn recovery(&self) -> Recovery {
        *self.recovery_lock()
    }

    /// The person started or restarted Tamma themselves: they are not quitting, and automatic
    /// restarts count from zero.
    fn person_took_over(&self, g: &mut Inner) {
        self.quit_dismissed();
        g.restart_policy.reset();
        self.cancel_recovery();
    }

    /// The data folder (and the home folder, for redacting it).
    fn resolve_root(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let home = user_home();
        #[cfg(test)]
        if let Some(root) = &self.seam.root {
            return (home, Some(root.clone()));
        }
        let env = std::env::var("TAMMA_HOME").ok();
        let root = ipc::tamma_home(env.as_deref(), home.as_deref());
        (home, root)
    }

    fn startup_wait(&self) -> Duration {
        #[cfg(test)]
        if let Some(wait) = self.seam.startup_wait {
            return wait;
        }
        AUTOSPAWN_WAIT
    }

    fn terminate_grace(&self) -> Duration {
        #[cfg(test)]
        if let Some(grace) = self.seam.terminate_grace {
            return grace;
        }
        TERMINATE_GRACE
    }

    fn lock_wait(&self) -> Duration {
        #[cfg(test)]
        if let Some(wait) = self.seam.lock_wait {
            return wait;
        }
        daemon_service::ATTACH_BUDGET
    }

    /// Emit the disconnected lifecycle and connection events after a restart stopped the old
    /// client and then failed to bring a replacement up.
    fn emit_restart_disconnected<R: Runtime>(app: &AppHandle<R>, g: &Inner) {
        if let Some(state) = app.try_state::<BridgeState>() {
            let _ = state.apply(app, LifecycleEvent::DaemonLost);
        }
        emit_bridge(
            app,
            &BridgeEvent::Connection {
                state: ConnectionState::Disconnected,
                daemon: None,
                reason: g.last_error.clone(),
                code: g.last_error_code,
            },
        );
    }

    /// Restart could not go ahead: say so and start nothing.
    fn restart_failed<R: Runtime>(app: &AppHandle<R>, g: &mut Inner, why: &str) -> CommandError {
        g.restarting = false;
        g.last_error = Some(format!("Tamma could not restart ({why})"));
        g.last_error_code = Some(start_code::RESTART_FAILED);
        g.last_error_folder = None;
        if g.client.is_none() {
            Self::emit_restart_disconnected(app, g);
        }
        err("DAEMON.RESTART_FAILED", why)
    }

    fn autospawn_allowed(&self) -> bool {
        #[cfg(test)]
        return self.seam.tammad.is_some();
        #[cfg(not(test))]
        std::env::var_os("TAMMA_NO_AUTOSPAWN").is_none()
    }

    fn spawn_service(
        &self,
        root: &std::path::Path,
        secret: &UserSessionSecret,
    ) -> Result<(std::process::Child, StderrTail, ParentLink), SpawnError> {
        #[cfg(test)]
        if let Some(bin) = &self.seam.tammad {
            return spawn_tammad_bin(bin, root, secret);
        }
        spawn_tammad(root, secret)
    }

    /// Try once to discover and dial `tammad` under `root`.
    async fn try_dial_once(
        root: &std::path::Path,
        timeout: Duration,
        user_session_secret: Option<&str>,
    ) -> Result<
        (Endpoint, Arc<DaemonClient>, mpsc::Receiver<Notification>),
        (Option<Endpoint>, ClientError),
    > {
        let endpoint = match daemon_client::discover_endpoint(root) {
            Ok(e) => e,
            Err(e) => return Err((None, e)),
        };
        match DaemonClient::connect_with_user_session(
            &endpoint,
            env!("CARGO_PKG_VERSION"),
            timeout,
            user_session_secret,
        )
        .await
        {
            Ok((client, notes)) => Ok((endpoint, client, notes)),
            Err(e) => Err((Some(endpoint), e)),
        }
    }

    /// Connect if not already connected. When no daemon is listening yet,
    /// auto-starts the bundled `tammad` sidecar (unless disabled in tests or
    /// via `TAMMA_NO_AUTOSPAWN=1`) and waits briefly for it to accept IPC.
    ///
    /// Only for app start and a person's own action (Retry, Reconnect): it also starts the count
    /// of automatic restarts over. Status polling uses [`Self::current`].
    pub async fn ensure_connected<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) -> LinkStatus {
        let _attempt = self.connecting.lock().await;
        self.person_took_over(&mut *self.inner.lock().await);
        self.connect_locked(app).await
    }

    /// [`Self::ensure_connected`] with the `connecting` lock already held.
    async fn connect_locked<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) -> LinkStatus {
        let dialing = Raised::start(&self.dialing);
        self.connect_attempt(app).await;
        // Reported after the attempt, so a failure never reads as "starting".
        drop(dialing);
        self.status().await
    }

    async fn connect_attempt<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        let (exiting, existing_secret) = {
            let g = self.inner.lock().await;
            (g.exiting, g.user_session_secret.clone())
        };
        if exiting || self.exit_decided() || self.client().await.is_some() {
            return;
        }
        let (home, root) = self.resolve_root();
        let Some(root) = root else {
            let mut g = self.inner.lock().await;
            g.last_error = Some("TAMMA_HOME is not an absolute path".into());
            g.last_error_code = Some(start_code::BAD_HOME);
            g.last_error_folder = None;
            return;
        };

        let mut attempt = Self::try_dial_once(
            &root,
            CONNECT_TIMEOUT,
            existing_secret.as_ref().map(UserSessionSecret::as_str),
        )
        .await;
        let mut spawn_err: Option<SpawnError> = None;
        let mut spawned = false;
        let mut exited: Option<EarlyExit> = None;

        let mut g = self.inner.lock().await;
        if let Some(child) = &mut g.child {
            if child.try_wait().ok().flatten().is_some() {
                g.child = None;
                g.user_session_secret = None;
            }
        }
        // A service another app launched, that this app holds no session for and whose app is
        // gone, is replaced rather than attached to (see `daemon_service`). Never one this app
        // owns right now, and never when this app could not start its own in its place. One
        // budget bounds the replacement and the wait for its lock together.
        //
        // If the running service behind `daemon.sock` is a DIFFERENT version from this app:
        // never attach silently. Check `daemon.activity` first:
        // - `0` (idle): ask ONLY this home's service to shut down cleanly via `daemon.shutdown`
        //   (never by process name), wait for its lock to release, and start this app's own.
        // - `> 0` (active or waiting work): never cancel silently; disconnect and report
        //   `START.OLD_SERVICE_BUSY` so the person can finish/stop those runs first.
        // - unsupported/error (or shutdown did not release the lock): disconnect and report
        //   `START.OLD_SERVICE_MANUAL` so the person knows to quit the previous app and retry.
        let budget = tokio::time::Instant::now() + daemon_service::ATTACH_BUDGET;
        let mut version_block: Option<(&'static str, String)> = None;
        if g.child.is_none() && !self.quit_blocked() {
            if let Ok((_, client, _)) = &attempt {
                let verified = client.ack().is_some_and(|a| a.user_session_verified);
                if !verified {
                    match client.status().await {
                        Ok(status) => {
                            let server_version = status["version"]
                                .as_str()
                                .map(str::to_owned)
                                .or_else(|| client.ack().map(|a| a.server.version));
                            let version_mismatch =
                                server_version.as_deref() != Some(daemon_service::APP_VERSION);
                            if version_mismatch {
                                let activity = client
                                    .call_with_timeout(
                                        "daemon.activity",
                                        json!({}),
                                        ACTIVITY_TIMEOUT,
                                    )
                                    .await
                                    .ok()
                                    .and_then(|v| v.as_i64());
                                let other_desktop_connected =
                                    status["desktop_sessions"].as_u64().is_some_and(|n| n > 0);
                                match activity {
                                    Some(0)
                                        if self.autospawn_allowed() && !other_desktop_connected =>
                                    {
                                        eprintln!(
                                            "Tamma: stopping idle background service of another version"
                                        );
                                        let drained_by = budget.min(
                                            tokio::time::Instant::now()
                                                + daemon_service::RETIRE_DRAIN,
                                        );
                                        let shutdown_ok =
                                            tokio::time::timeout_at(drained_by, client.shutdown())
                                                .await
                                                .is_ok_and(|r| r.is_ok());
                                        let _ =
                                            tokio::time::timeout_at(drained_by, client.closed())
                                                .await;
                                        if shutdown_ok
                                            && daemon_service::wait_lock_released(&root, drained_by)
                                                .await
                                        {
                                            attempt = Err((None, ClientError::Closed));
                                        } else {
                                            client.close();
                                            version_block = Some((
                                                start_code::OLD_SERVICE_MANUAL,
                                                "An older Tamma background service is still running and could not be stopped automatically.".into(),
                                            ));
                                        }
                                    }
                                    Some(0) => {
                                        client.close();
                                        version_block = Some((
                                            start_code::OLD_SERVICE_MANUAL,
                                            "An older Tamma background service is still running; stop it manually before retrying.".into(),
                                        ));
                                    }
                                    Some(n) if n > 0 => {
                                        client.close();
                                        version_block = Some((
                                            start_code::OLD_SERVICE_BUSY,
                                            format!(
                                                "An older Tamma background service is still running with {n} active or waiting run(s)."
                                            ),
                                        ));
                                    }
                                    _ => {
                                        client.close();
                                        version_block = Some((
                                            start_code::OLD_SERVICE_MANUAL,
                                            "An older Tamma background service is still running and does not report active work.".into(),
                                        ));
                                    }
                                }
                            } else if self.autospawn_allowed() {
                                let recorded = owned_instance(&root, &status, None).is_some();
                                let legacy_gone =
                                    status.get("desktop_child").is_none() && recorded && {
                                        let (root, status) = (root.clone(), status.clone());
                                        tokio::task::spawn_blocking(move || {
                                            daemon_service::legacy_app_gone(&root, &status)
                                        })
                                        .await
                                        .unwrap_or(false)
                                    };
                                let stale = daemon_service::stale_service(
                                    &status,
                                    verified,
                                    recorded,
                                    legacy_gone,
                                    daemon_service::APP_VERSION,
                                    daemon_service::APP_BUILD,
                                );
                                if let Some(why) = stale {
                                    eprintln!("Tamma: replacing the background service ({why:?})");
                                    if daemon_service::retire(&root, client, &status, budget).await
                                    {
                                        attempt = Err((None, ClientError::Closed));
                                    } else {
                                        eprintln!(
                                            "Tamma: the previous background service did not stop"
                                        );
                                        attempt =
                                            Self::try_dial_once(&root, CONNECT_TIMEOUT, None).await;
                                    }
                                }
                            }
                        }
                        // It answered hello but is going away (its app just exited and it
                        // drains): wait for it below and start this app's own.
                        Err(_) => attempt = Err((None, ClientError::Closed)),
                    }
                }
            }
        }
        if let Some((code, reason)) = version_block {
            g.endpoint = None;
            g.endpoint_display = Some(ipc::redact_home(&root, home.as_deref()));
            g.last_error_code = Some(code);
            g.last_error = Some(reason.clone());
            g.last_error_folder = None;
            emit_bridge(
                app,
                &BridgeEvent::Connection {
                    state: ConnectionState::Disconnected,
                    daemon: None,
                    reason: Some(reason),
                    code: Some(code),
                },
            );
            return;
        }
        // A connection that closed while attaching is not one to publish.
        if attempt.as_ref().is_ok_and(|(_, c, _)| c.is_closed()) {
            attempt = Err((None, ClientError::Closed));
        }
        if attempt.is_err() && g.child.is_none() && self.autospawn_allowed() {
            // A service that is still draining (e.g. the previous app's, after an update) keeps
            // the state root lock: a new one started now would only find it held. Quit ends
            // the wait.
            if !daemon_service::lock_released(&root) {
                tokio::select! {
                    _ = daemon_service::wait_lock_released(&root, budget) => {}
                    () = self.until_quit() => {}
                }
            }
            let secret = UserSessionSecret::generate();
            // Quit asked for while this attempt dialed or waited: start nothing.
            let quitting = g.exiting || self.quit_blocked();
            let spawned_service = if quitting {
                Err(SpawnError {
                    code: start_code::NOT_RUNNING,
                    message: "Tamma is quitting".to_owned(),
                })
            } else {
                self.spawn_service(&root, &secret)
            };
            match spawned_service {
                Ok((child, tail, link)) => {
                    spawned = true;
                    g.child = Some(child);
                    g.parent_link = link;
                    g.user_session_secret = Some(secret.clone());
                    let deadline = tokio::time::Instant::now() + self.startup_wait();
                    while tokio::time::Instant::now() < deadline {
                        // Quit takes over the service from here.
                        if self.quit_blocked() {
                            break;
                        }
                        tokio::time::sleep(AUTOSPAWN_POLL).await;
                        attempt =
                            Self::try_dial_once(&root, CONNECT_TIMEOUT, Some(secret.as_str()))
                                .await;
                        if attempt.is_ok() {
                            break;
                        }
                        // Exited before it could answer: stop waiting and say why.
                        if let Some(exit) = g.child.as_mut().and_then(|c| early_exit(c, &tail)) {
                            exited = Some(exit);
                            g.child = None;
                            g.user_session_secret = None;
                            break;
                        }
                    }
                }
                Err(e) => {
                    spawn_err = Some(e);
                }
            }
        }

        match attempt {
            Ok((endpoint, client, notes)) => {
                g.owned_instance = client
                    .status()
                    .await
                    .ok()
                    .and_then(|status| owned_instance(&root, &status, g.child.as_mut()));
                g.publication = g.owned_instance.as_ref().and_then(|_| {
                    let path = root.join("daemon.pid");
                    std::fs::read(&path).ok().map(|bytes| (path, bytes))
                });
                g.endpoint_display = Some(ipc::redact_home(&endpoint.path, home.as_deref()));
                g.endpoint = Some(endpoint);
                g.client = Some(client.clone());
                g.notes = Some(notes);
                g.last_error = None;
                g.last_error_code = None;
                g.last_error_folder = None;
                let info = info_for(&client, g.endpoint.as_ref());
                emit_bridge(
                    app,
                    &BridgeEvent::Connection {
                        state: ConnectionState::Connected,
                        daemon: info,
                        reason: None,
                        code: None,
                    },
                );
                drop(g);
                self.spawn_watchdog(app.clone(), client);
            }
            Err((endpoint, e)) => {
                match endpoint {
                    Some(ep) => {
                        g.endpoint_display = Some(ipc::redact_home(&ep.path, home.as_deref()));
                        g.endpoint = Some(ep);
                    }
                    None => {
                        g.endpoint = None;
                        g.endpoint_display = Some(ipc::redact_home(&root, home.as_deref()));
                    }
                }
                let missing = matches!(&e, ClientError::Io(io)
                    if matches!(io.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused));
                if let Some(exit) = &exited {
                    let failure = classify_early_exit(exit, &root);
                    g.last_error_code = Some(failure.code);
                    g.last_error = Some(failure.detail);
                    g.last_error_folder = failure
                        .folder
                        .map(|f| ipc::redact_home(&f, home.as_deref()));
                } else {
                    let child_alive = g.child.is_some();
                    g.last_error_code = Some(connect_failure_code(
                        spawn_err.as_ref(),
                        spawned,
                        child_alive,
                        &e,
                    ));
                    g.last_error_folder = None;
                    g.last_error = Some(match spawn_err {
                        Some(se) => format!("Tamma isn't running ({se})"),
                        None if missing => "Tamma isn't running".into(),
                        None => format!("Tamma could not connect ({e})"),
                    });
                }
                drop(g);
            }
        }
    }

    /// Serialize quit with startup. Only the connection proven to belong to
    /// our child (possibly from an earlier launch) receives shutdown.
    ///
    /// Bounded by [`QUIT_BUDGET`]: a service that does not answer or stop in time, or a startup
    /// that holds the link that long, never keeps the app from quitting. An update being
    /// installed is the exception: Quit waits for it to finish. `Some(count)` asks the person
    /// first; `None` means exit now.
    pub async fn quit(&self, confirmed: bool) -> Option<i64> {
        self.quit_within(confirmed, QUIT_BUDGET).await
    }

    async fn quit_within(&self, confirmed: bool, budget: Duration) -> Option<i64> {
        use std::sync::atomic::Ordering;
        // From here until the person cancels, nothing restarts the service on its own. A
        // confirmed Quit always exits: closing the prompt meanwhile can't lift that.
        self.quit_requested.store(true, Ordering::SeqCst);
        if confirmed {
            self.exit_decided.store(true, Ordering::SeqCst);
        }
        self.cancel_recovery();
        let deadline = tokio::time::Instant::now() + budget;
        let stop = async {
            let _attempt = self.connecting.lock().await;
            let mut g = self.inner.lock().await;
            if g.exiting {
                return None;
            }
            let confirmed = self.quit_prompt_open.swap(false, Ordering::SeqCst)
                || confirmed
                || self.exit_decided();
            if confirmed {
                self.exit_decided.store(true, Ordering::SeqCst);
            }
            let count = Self::stop_for_exit(&mut g, confirmed, false, deadline)
                .await
                .unwrap_or(None);
            g.exiting = count.is_none();
            self.quit_prompt_open
                .store(count.is_some(), Ordering::SeqCst);
            count
        };
        tokio::pin!(stop);
        // A moment past the deadline, for ending a child that ignored the request.
        let count = match tokio::time::timeout_at(deadline + Duration::from_secs(2), &mut stop)
            .await
        {
            Ok(count) => count,
            // Exiting now could leave a half-installed app.
            Err(_) if self.installing() => {
                eprintln!("Tamma: quitting once the update is installed");
                stop.await
            }
            Err(_) => {
                eprintln!("Tamma: the background service did not stop in time; quitting anyway");
                None
            }
        };
        if count.is_none() {
            self.exit_decided.store(true, Ordering::SeqCst);
        } else {
            // The prompt opens now: hold restarts even if an earlier prompt was dismissed while
            // this one waited on the service.
            self.quit_requested.store(true, Ordering::SeqCst);
            self.cancel_recovery();
        }
        count
    }

    pub(crate) async fn install_when_ready(
        &self,
        confirmed: bool,
        install: impl FnOnce() -> Result<(), ()>,
    ) -> Result<Option<i64>, ()> {
        // Set before taking the link, so a Quit that times out waiting for it knows why.
        let _installing = Raised::start(&self.installing);
        let _attempt = self.connecting.lock().await;
        let mut g = self.inner.lock().await;
        if g.exiting {
            return Ok(None);
        }
        let deadline = tokio::time::Instant::now() + QUIT_BUDGET;
        if let Some(count) = Self::stop_for_exit(&mut g, confirmed, true, deadline).await? {
            return Ok(Some(count));
        }
        install()?;
        g.exiting = true;
        Ok(None)
    }

    // An explicit quit can terminate our child at the deadline. Installation
    // needs a clean shutdown and can be retried if the service is still busy.
    // Every wait, including each request, ends by `deadline`.
    async fn stop_for_exit(
        g: &mut Inner,
        confirmed: bool,
        require_clean: bool,
        deadline: tokio::time::Instant,
    ) -> Result<Option<i64>, ()> {
        let left = || deadline.saturating_duration_since(tokio::time::Instant::now());
        // A connection that already closed can neither answer nor be asked to stop.
        let live = g.client.clone().filter(|c| !c.is_closed());
        let mut asked_to_stop = false;
        if let (Some(_), Some(client)) = (&g.owned_instance, &live) {
            if !confirmed {
                // Fail closed: a service that does not answer may still be running work, so the
                // person is asked (-1: Tamma could not check).
                let count = client
                    .call_with_timeout("daemon.activity", json!({}), ACTIVITY_TIMEOUT.min(left()))
                    .await
                    .ok()
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                if count != 0 {
                    return Ok(Some(count));
                }
            }
            asked_to_stop = true;
            let acknowledged = client.shutdown_within(left()).await;
            if require_clean && !matches!(acknowledged, Ok(true)) {
                return Err(());
            }
            let closed = tokio::time::timeout_at(deadline, client.closed()).await;
            if require_clean && closed.is_err() {
                return Err(());
            }
        } else if !confirmed && Self::unreachable_service_may_run(g) {
            // Not connected, but a service this app launched may still be running: it may have
            // work Tamma can't see.
            return Ok(Some(-1));
        }
        // Not connected and nothing this app launched is still running: nothing to protect.
        if let Some(child) = &mut g.child {
            while child.try_wait().map_err(|_| ())?.is_none() {
                if tokio::time::Instant::now() >= deadline {
                    if require_clean {
                        return Err(());
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                tokio::time::sleep(AUTOSPAWN_POLL).await;
            }
            g.child = None;
        } else if let Some((path, contents)) = g
            .publication
            .as_ref()
            .filter(|_| asked_to_stop || require_clean)
        {
            // Connection shutdown precedes the final store flush. The service
            // unpublishes this exact record only after it has drained. A service that was
            // never asked to stop (its connection was already gone) is not waited for.
            while tokio::time::Instant::now() < deadline
                && std::fs::read(path).ok().as_ref() == Some(contents)
            {
                tokio::time::sleep(AUTOSPAWN_POLL).await;
            }
            if require_clean && std::fs::read(path).ok().as_ref() == Some(contents) {
                return Err(());
            }
        }
        Ok(None)
    }

    /// Whether a service this app launched may still run although it can't be reached. Only
    /// proof counts as gone: the child's exit status, and for a service this app recorded as
    /// its own (possibly launched by an earlier run) the released state lock.
    fn unreachable_service_may_run(g: &mut Inner) -> bool {
        if let Some(child) = g.child.as_mut() {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                return true;
            }
        }
        if g.owned_instance.is_none() {
            return false;
        }
        match g
            .publication
            .as_ref()
            .and_then(|(path, _)| path.parent().map(std::path::Path::to_path_buf))
        {
            Some(root) => !daemon_service::lock_released(&root),
            None => true,
        }
    }

    /// Checks active work and gracefully stops the currently connected daemon (even if it was
    /// started from the CLI rather than by Desktop) so Desktop can relaunch it with a fresh
    /// capability session. Returns `Ok(Some(active_count))` without stopping when `!confirmed`
    /// and active work is running (or activity cannot be determined).
    async fn stop_current_for_restart(
        g: &mut Inner,
        root: &std::path::Path,
        confirmed: bool,
    ) -> Result<Option<i64>, CommandError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(16);
        let live = g.client.clone().filter(|c| !c.is_closed());
        if let Some(client) = live {
            if !confirmed {
                let count = client
                    .call("daemon.activity", json!({}))
                    .await
                    .ok()
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                if count != 0 {
                    return Ok(Some(count));
                }
            }
            let pid_path = root.join("daemon.pid");
            let prev_pid = std::fs::read(&pid_path).ok();
            g.restarting = true;
            g.client = None;
            g.notes = None;
            g.owned_instance = None;
            g.publication = None;
            g.user_session_secret = None;
            let _ = client.shutdown().await;
            let _ = tokio::time::timeout_at(deadline, client.closed()).await;
            if let Some(child) = &mut g.child {
                while matches!(child.try_wait(), Ok(None)) {
                    if tokio::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    tokio::time::sleep(AUTOSPAWN_POLL).await;
                }
                g.child = None;
            } else if let Some(prev) = prev_pid {
                while tokio::time::Instant::now() < deadline
                    && std::fs::read(&pid_path).ok().as_ref() == Some(&prev)
                {
                    tokio::time::sleep(AUTOSPAWN_POLL).await;
                }
            }
        }
        Ok(None)
    }

    /// Why Desktop must not stop and relaunch the connected service: only one Desktop started
    /// and verified may be restarted. A service started from the command line leaves Desktop
    /// read-only, and relaunching it here would hand Desktop (or a compromised page) the
    /// capability and native consent without a person deciding. `None` when nothing is
    /// connected (starting one is not taking one over).
    fn restart_refusal(g: &Inner) -> Option<CommandError> {
        let live = g.client.as_ref().filter(|c| !c.is_closed())?;
        let verified = live.ack().is_some_and(|ack| ack.user_session_verified);
        if g.owned_instance.is_some() && g.user_session_secret.is_some() && verified {
            return None;
        }
        Some(err(
            "DAEMON.NOT_OWNED",
            "Tamma is running from the command line. Restart it there, or quit it and open Tamma again.",
        ))
    }

    /// Gracefully stops the `tammad` Desktop started and verified, after checking active work,
    /// and relaunches it with a fresh per-launch capability secret. A service Desktop does not
    /// own is never stopped or replaced ([`Self::restart_refusal`]).
    pub async fn restart_owned<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        confirmed: bool,
    ) -> Result<RestartOutcome, CommandError> {
        let _attempt = self.connecting.lock().await;
        let (home, root) = self.resolve_root();
        let root =
            root.ok_or_else(|| err("DAEMON.BAD_HOME", "TAMMA_HOME is not an absolute path"))?;

        let mut g = self.inner.lock().await;
        if g.exiting || self.exit_decided() {
            return Err(err("DAEMON.EXITING", "Tamma is shutting down"));
        }
        self.person_took_over(&mut g);
        if let Some(refusal) = Self::restart_refusal(&g) {
            return Err(refusal);
        }
        if let Some(active_count) = Self::stop_current_for_restart(&mut g, &root, confirmed).await?
        {
            return Ok(RestartOutcome::NeedsConfirm { active_count });
        }

        // A service this app launched that it can't reach: stop it before starting another, or
        // the new one would replace it unseen. It may be running work Tamma can't check.
        if let Some(mut child) = g.child.take() {
            match child.try_wait() {
                Ok(Some(_)) => {}
                Ok(None) => {
                    if !confirmed {
                        g.child = Some(child);
                        return Ok(RestartOutcome::NeedsConfirm { active_count: -1 });
                    }
                    g.restarting = true;
                    if !end_child(&mut child, self.terminate_grace()).await {
                        g.child = Some(child);
                        return Err(Self::restart_failed(
                            app,
                            &mut g,
                            "the background service it started did not stop",
                        ));
                    }
                }
                // Its state can't be read: it may still run, and signalling it is not safe.
                Err(_) => {
                    g.child = Some(child);
                    return Err(Self::restart_failed(
                        app,
                        &mut g,
                        "it could not tell whether the background service it started is running",
                    ));
                }
            }
            // That service is gone, and with it what this app knew about it.
            g.user_session_secret = None;
            g.owned_instance = None;
            g.publication = None;
        }
        // The stopped service keeps the state lock until it has exited; Quit ends the wait.
        let mut released = true;
        if !daemon_service::lock_released(&root) {
            let budget = tokio::time::Instant::now() + self.lock_wait();
            released = tokio::select! {
                released = daemon_service::wait_lock_released(&root, budget) => released,
                () = self.until_quit() => false,
            };
        }
        // Quit was asked for while the old service stopped: start nothing.
        if self.quit_blocked() {
            g.restarting = false;
            return Err(err("DAEMON.EXITING", "Tamma is shutting down"));
        }
        // Another service still holds the data folder: a second one must not start.
        if !released {
            return Err(Self::restart_failed(
                app,
                &mut g,
                "a background service is still using Tamma's data folder",
            ));
        }
        let secret = UserSessionSecret::generate();
        let (child, tail, link) = match self.spawn_service(&root, &secret) {
            Ok(c) => c,
            Err(e) => {
                g.restarting = false;
                g.last_error = Some(format!("Tamma could not restart ({e})"));
                g.last_error_code = Some(start_code::RESTART_FAILED);
                g.last_error_folder = None;
                Self::emit_restart_disconnected(app, &g);
                return Err(err("DAEMON.RESTART_FAILED", e.message));
            }
        };
        g.child = Some(child);
        g.parent_link = link;
        g.user_session_secret = Some(secret.clone());

        let mut attempt = Err((None, ClientError::Closed));
        let mut exited: Option<EarlyExit> = None;
        let deadline = tokio::time::Instant::now() + self.startup_wait();
        while tokio::time::Instant::now() < deadline {
            // Quit takes over the service from here.
            if self.quit_blocked() {
                break;
            }
            tokio::time::sleep(AUTOSPAWN_POLL).await;
            attempt = Self::try_dial_once(&root, CONNECT_TIMEOUT, Some(secret.as_str())).await;
            if attempt.is_ok() {
                break;
            }
            if let Some(exit) = g.child.as_mut().and_then(|c| early_exit(c, &tail)) {
                exited = Some(exit);
                g.child = None;
                g.user_session_secret = None;
                break;
            }
        }

        match attempt {
            Ok((endpoint, client, notes)) => {
                g.owned_instance = client
                    .status()
                    .await
                    .ok()
                    .and_then(|status| owned_instance(&root, &status, g.child.as_mut()));
                g.publication = g.owned_instance.as_ref().and_then(|_| {
                    let path = root.join("daemon.pid");
                    std::fs::read(&path).ok().map(|bytes| (path, bytes))
                });
                g.endpoint_display = Some(ipc::redact_home(&endpoint.path, home.as_deref()));
                g.endpoint = Some(endpoint);
                g.client = Some(client.clone());
                g.notes = None;
                g.last_error = None;
                g.last_error_code = None;
                g.last_error_folder = None;
                g.restarting = false;
                let info = info_for(&client, g.endpoint.as_ref())
                    .expect("try_dial_once negotiated daemon.hello");
                if let Some(state) = app.try_state::<BridgeState>() {
                    let _ = state.apply(app, LifecycleEvent::DaemonAttached);
                }
                emit_bridge(
                    app,
                    &BridgeEvent::Connection {
                        state: ConnectionState::Connected,
                        daemon: Some(info.clone()),
                        reason: None,
                        code: None,
                    },
                );
                drop(g);
                self.spawn_watchdog(app.clone(), client.clone());
                tauri::async_runtime::spawn(forward(app.clone(), client, notes));
                Ok(RestartOutcome::Restarted { daemon: info })
            }
            Err((_, e)) => {
                g.restarting = false;
                let msg = format!("Tamma could not reconnect after restart ({e})");
                g.last_error = Some(msg.clone());
                g.last_error_code = Some(start_code::RESTART_FAILED);
                g.last_error_folder = None;
                // A refused folder is the more useful explanation than "didn't come back".
                if let Some(failure) = exited.as_ref().map(|x| classify_early_exit(x, &root)) {
                    if failure.code == start_code::FOLDER_ACCESS {
                        g.last_error = Some(failure.detail);
                        g.last_error_code = Some(failure.code);
                        g.last_error_folder = failure
                            .folder
                            .map(|f| ipc::redact_home(&f, home.as_deref()));
                    }
                }
                Self::emit_restart_disconnected(app, &g);
                Err(err("DAEMON.RESTART_FAILED", msg))
            }
        }
    }

    /// Detect daemon loss (crash, drain-complete, or shutdown) and drive the
    /// lifecycle honestly.
    fn spawn_watchdog<R: Runtime>(
        self: &Arc<Self>,
        app: AppHandle<R>,
        client: Arc<DaemonClient>,
    ) -> tauri::async_runtime::JoinHandle<()> {
        let link = self.clone();
        tauri::async_runtime::spawn(async move {
            client.closed().await;
            let (owned_lost, generation) = {
                let mut g = link.inner.lock().await;
                // The generation this loss belongs to: a takeover after it drops the restart.
                let generation = link.recovery().generation;
                let current = g.client.as_ref().is_some_and(|c| Arc::ptr_eq(c, &client));
                if g.restarting || !current {
                    return;
                }
                g.client = None;
                g.notes = None;
                g.last_error = Some("Tamma closed the connection".into());
                g.last_error_code = Some(start_code::CONNECTION_LOST);
                g.last_error_folder = None;
                if let Some(state) = app.try_state::<BridgeState>() {
                    let _ = state.apply(&app, LifecycleEvent::DaemonLost);
                }
                emit_bridge(
                    &app,
                    &BridgeEvent::Connection {
                        state: ConnectionState::Disconnected,
                        daemon: None,
                        reason: Some("Tamma closed the connection".into()),
                        code: Some(start_code::CONNECTION_LOST),
                    },
                );
                (g.owned_instance.is_some(), generation)
            };
            // Only a service this app launched is started again; one started from the command
            // line is the person's to restart.
            if owned_lost && link.autospawn_allowed() {
                link.recover(app, generation).await;
            }
        })
    }

    /// Decide what follows the loss of this app's service at `now`, for the recovery started in
    /// `generation`. Never a restart while Quit is pending or the app is exiting, nor for a
    /// generation the person or Quit already took over.
    fn plan_restart(&self, g: &mut Inner, generation: u64, now: std::time::Instant) -> RestartPlan {
        if g.exiting || g.restarting || g.client.as_ref().is_some_and(|c| !c.is_closed()) {
            return RestartPlan::Skip;
        }
        // Checked and marked in one step: Quit raises its flag before it takes this lock to
        // cancel, so either the check sees Quit or the cancel clears this plan.
        let mut r = self.recovery_lock();
        if self.quit_blocked() || r.generation != generation || r.pending {
            return RestartPlan::Skip;
        }
        match g.restart_policy.next(now) {
            Some(delay) => {
                r.pending = true;
                RestartPlan::After(delay)
            }
            None => {
                g.last_error = Some(format!(
                    "Tamma stopped {RESTART_LIMIT} times in {} minutes and was not started again",
                    RESTART_WINDOW.as_secs() / 60
                ));
                g.last_error_code = Some(start_code::STOPPED);
                g.last_error_folder = None;
                RestartPlan::Stop
            }
        }
    }

    /// After this app's service was lost: start it again with backoff, up to the limit, then
    /// stay stopped and say so (the person can start it again from Reconnect or Retry). Ends
    /// early, touching nothing, once the person or Quit takes over ([`Self::cancel_recovery`]).
    async fn recover<R: Runtime>(self: &Arc<Self>, app: AppHandle<R>, generation: u64) {
        loop {
            // Listening before planning, so a takeover right after the plan still wakes us.
            let cancelled = self.restart_cancel.notified();
            tokio::pin!(cancelled);
            cancelled.as_mut().enable();
            let plan = {
                let mut g = self.inner.lock().await;
                self.plan_restart(&mut g, generation, std::time::Instant::now())
            };
            match plan {
                RestartPlan::Skip => return,
                RestartPlan::Stop => {
                    eprintln!(
                        "Tamma: the background service keeps stopping; not starting it again"
                    );
                    emit_bridge(
                        &app,
                        &BridgeEvent::Connection {
                            state: ConnectionState::Disconnected,
                            daemon: None,
                            reason: Some("Tamma stopped".into()),
                            code: Some(start_code::STOPPED),
                        },
                    );
                    return;
                }
                RestartPlan::After(delay) => {
                    let due = tokio::time::Instant::now() + delay;
                    loop {
                        tokio::select! {
                            () = tokio::time::sleep_until(due) => break,
                            () = &mut cancelled => {
                                // Listen again first, so a takeover right after this check
                                // still wakes us.
                                cancelled.set(self.restart_cancel.notified());
                                cancelled.as_mut().enable();
                                // Taken over: `cancel_recovery` already cleared what this planned.
                                if self.recovery().generation != generation {
                                    return;
                                }
                                // Woken for nothing: keep waiting.
                            }
                        }
                    }
                    if !self.restart_after_loss(&app, generation).await {
                        return;
                    }
                }
            }
        }
    }

    /// One automatic restart for `generation`. Returns whether it should be tried again (it ran
    /// and failed).
    async fn restart_after_loss<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        generation: u64,
    ) -> bool {
        let _attempt = self.connecting.lock().await;
        {
            let g = self.inner.lock().await;
            {
                let mut r = self.recovery_lock();
                // Taken over while waiting for the link: that generation's state is not ours.
                if r.generation != generation {
                    return false;
                }
                r.pending = false;
            }
            // Quit, an update or the person's own Retry got here first.
            if g.exiting
                || self.quit_blocked()
                || self.installing()
                || g.client.as_ref().is_some_and(|c| !c.is_closed())
            {
                return false;
            }
        }
        eprintln!("Tamma: starting the background service again");
        let state = app.try_state::<BridgeState>();
        if let Some(state) = &state {
            if matches!(
                state.lifecycle(),
                crate::lifecycle::LifecycleState::Starting
                    | crate::lifecycle::LifecycleState::Detached
                    | crate::lifecycle::LifecycleState::Failed
            ) {
                let _ = state.apply(app, LifecycleEvent::BeginConnect);
            }
        }
        let status = self.connect_locked(app).await;
        if let Some(state) = &state {
            if state.lifecycle() == crate::lifecycle::LifecycleState::Connecting {
                let _ = state.apply(
                    app,
                    if status.connected {
                        LifecycleEvent::DaemonAttached
                    } else {
                        LifecycleEvent::DaemonUnavailable
                    },
                );
            }
        }
        if !status.connected {
            return true;
        }
        // The UI is already listening: forward the new service's events as a restart does.
        let (client, notes) = {
            let mut g = self.inner.lock().await;
            (g.client.clone(), g.notes.take())
        };
        if let (Some(client), Some(notes)) = (client, notes) {
            tauri::async_runtime::spawn(forward(app.clone(), client, notes));
        }
        false
    }

    /// Start forwarding the event stream. Called by the UI after its single
    /// `listen()` is registered, so no event can be emitted into the void.
    pub async fn attach<R: Runtime>(&self, app: AppHandle<R>) -> Result<DaemonInfo, CommandError> {
        // A fresh page has no quit prompt open (one shown before it loaded is gone).
        self.quit_dismissed();
        let mut g = self.inner.lock().await;
        let client = g
            .client
            .clone()
            .filter(|c| !c.is_closed())
            .ok_or_else(|| err("DAEMON.NOT_CONNECTED", "Tamma isn't connected"))?;
        let info = info_for(&client, g.endpoint.as_ref())
            .ok_or_else(|| err("DAEMON.NOT_CONNECTED", "Tamma is still connecting"))?;
        let notes = g.notes.take();
        drop(g);
        match notes {
            Some(notes) => {
                tauri::async_runtime::spawn(forward(app, client, notes));
            }
            None => {
                // Already forwarding (e.g. the webview reloaded): re-hydrate so
                // the fresh UI starts from a complete projection.
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = hydrate(&app, &client, None).await {
                        emit_bridge(&app, &disconnected_event(&e));
                    }
                });
            }
        }
        Ok(info)
    }

    /// The background service for Settings: version, whether this app is connected to it and
    /// holds its session, and its uptime. From the live connection only; never a path.
    pub async fn service_info(&self) -> daemon_service::ServiceInfo {
        let Some(client) = self.client().await else {
            return daemon_service::ServiceInfo::from_status(None, false);
        };
        let verified = client.ack().is_some_and(|a| a.user_session_verified);
        let status = client.status().await.ok();
        daemon_service::ServiceInfo::from_status(status.as_ref(), verified)
    }

    /// Submit one validated event and translate the outcome into a receipt.
    pub async fn submit(&self, event: NewEvent) -> Result<Receipt, CommandError> {
        let client = self
            .client()
            .await
            .ok_or_else(|| err("DAEMON.NOT_CONNECTED", "Tamma isn't connected"))?;
        let (command_id, result) = client.submit(vec![event]).await;
        Ok(receipt_for(command_id, result))
    }
}

pub fn receipt_for(command_id: String, result: Result<Value, ClientError>) -> Receipt {
    match result {
        Ok(_) => Receipt {
            command_id,
            state: ReceiptState::Committed,
            reason: None,
        },
        Err(e) if e.outcome_unknown() => Receipt {
            command_id,
            state: ReceiptState::Unknown,
            reason: Some(e.to_string()),
        },
        Err(e) => Receipt {
            command_id,
            state: ReceiptState::Denied,
            reason: Some(match e {
                ClientError::Rpc(rpc) => rpc.message,
                other => other.to_string(),
            }),
        },
    }
}

fn disconnected_event(e: &ClientError) -> BridgeEvent {
    BridgeEvent::Connection {
        state: ConnectionState::Disconnected,
        daemon: None,
        reason: Some(e.to_string()),
        code: Some(start_code::CONNECTION_LOST),
    }
}

fn hydrate_page_event(
    events: Vec<Value>,
    high_water: u64,
    reset: bool,
    first: bool,
) -> BridgeEvent {
    BridgeEvent::Events {
        events,
        high_water,
        reset: reset && first,
        replay: reset,
    }
}

/// Converts materialized `events.bootstrap` rows into synthetic `seq: "0"` projection events
/// applied on page 1 (`reset: true`) before the bounded tail replay, so projects and unfinished
/// workflows older than [`HYDRATE_CAP`] never vanish on restart while newer tail events cleanly
/// override them.
fn bootstrap_events(snap: &daemon_client::BootstrapSnapshot) -> Vec<Value> {
    let mut out = Vec::new();
    for row in &snap.projects {
        if row.status == "registration_removed" {
            continue;
        }
        let state = row.state.as_object();
        let mut payload = serde_json::Map::new();
        payload.insert("projectId".into(), json!(row.id));
        if let Some(obj) = state {
            for key in [
                "name",
                "registered",
                "repoPath",
                "repo_path",
                "path",
                "branch",
                "git",
                "currentTask",
                "scratch",
            ] {
                if let Some(v) = obj.get(key) {
                    payload.insert(key.into(), v.clone());
                }
            }
        }
        if !payload.contains_key("registered") {
            payload.insert("registered".into(), json!(true));
        }
        out.push(json!({
            "seq": "0",
            "event_id": format!("bootstrap:project:{}", row.id),
            "type": "PROJECT.REGISTRATION.RECORDED",
            "recorded_at": row.updated_at,
            "payload": Value::Object(payload),
        }));
        if state
            .and_then(|o| o.get("completed"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            out.push(json!({
                "seq": "0",
                "event_id": format!("bootstrap:project-completed:{}", row.id),
                "type": "PROJECT.COMPLETION.FLAGGED",
                "recorded_at": row.updated_at,
                "payload": {
                    "projectId": row.id,
                    "completed": true,
                },
            }));
        }
    }
    for row in &snap.workflows {
        let state = row.state.as_object();
        let def_id = state
            .and_then(|o| o.get("definition_id").or_else(|| o.get("definitionId")))
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(def_id, "status-answer" | "status_answer") {
            continue;
        }
        let project_id = state
            .and_then(|o| o.get("project_id").or_else(|| o.get("projectId")))
            .and_then(Value::as_str)
            .unwrap_or("default");
        let title = state
            .and_then(|o| o.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push(json!({
            "seq": "0",
            "event_id": format!("bootstrap:workflow:{}", row.id),
            "type": "WORKFLOW.RUN.STARTED",
            "recorded_at": row.updated_at,
            "payload": {
                "project_id": project_id,
                "workflow_id": row.id,
                "definition_id": def_id,
                "title": title,
            },
        }));
        let st = row.status.to_ascii_lowercase();
        if st.contains("waiting") || st.contains("escalated") || st.contains("paused") {
            out.push(json!({
                "seq": "0",
                "event_id": format!("bootstrap:workflow-wait:{}", row.id),
                "type": "WORKFLOW.RUN.WAITING",
                "recorded_at": row.updated_at,
                "payload": {
                    "project_id": project_id,
                    "workflow_id": row.id,
                },
            }));
        }
    }
    out
}

/// Page `(from, head]` through `events.replay`, emitting one UI batch per page.
/// `from = None` hydrates the most recent [`HYDRATE_CAP`] events with `reset` on
/// page 1 and `replay = true` on every page; when older history is skipped
/// (`head > HYDRATE_CAP`), active projects and unfinished workflows are loaded
/// first via `events.bootstrap` so they never vanish on restart.
/// Returns the cursor (last seq seen).
async fn hydrate<R: Runtime>(
    app: &AppHandle<R>,
    client: &DaemonClient,
    from: Option<u64>,
) -> Result<u64, ClientError> {
    let reset = from.is_none();
    let mut cursor = match from {
        Some(seq) => seq,
        None => {
            let head = client
                .status()
                .await
                .ok()
                .and_then(|s| daemon_client::seq_of(s.get("head")))
                .or_else(|| client.ack().map(|a| a.head))
                .unwrap_or(0);
            head.saturating_sub(HYDRATE_CAP)
        }
    };
    let mut seed = if reset && cursor > 0 {
        match client.bootstrap().await {
            Ok(snap) => bootstrap_events(&snap),
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let mut first = true;
    loop {
        let mut page = client.replay(cursor, daemon_client::REPLAY_WINDOW).await?;
        let advanced = page.next_after_seq > cursor;
        cursor = cursor.max(page.next_after_seq);
        if first && !seed.is_empty() {
            seed.append(&mut page.events);
            page.events = std::mem::take(&mut seed);
        }
        if first || !page.events.is_empty() {
            emit_bridge(app, &hydrate_page_event(page.events, cursor, reset, first));
        }
        first = false;
        if !page.has_more || !advanced {
            return Ok(cursor);
        }
    }
}

/// Hydrate, subscribe once, then forward notifications until the connection ends.
async fn forward<R: Runtime>(
    app: AppHandle<R>,
    client: Arc<DaemonClient>,
    mut notes: mpsc::Receiver<Notification>,
) {
    let store_id = client.ack().map(|a| a.store_id);
    let mut cursor = match hydrate(&app, &client, None).await {
        Ok(c) => c,
        Err(e) => {
            client.close();
            emit_bridge(&app, &disconnected_event(&e));
            return;
        }
    };
    match client.subscribe(cursor, store_id.as_deref()).await {
        Ok(v) => {
            if let Some(sync) = v.get("sync") {
                cursor = apply_sync(&app, &client, sync, cursor).await;
            }
        }
        Err(e) => {
            client.close();
            emit_bridge(&app, &disconnected_event(&e));
            return;
        }
    }
    while let Some(note) = notes.recv().await {
        match note.method.as_str() {
            "events.delta" => {
                let mut sync = note.params.clone();
                if let Some(obj) = sync.as_object_mut() {
                    obj.insert("mode".into(), json!("delta"));
                }
                cursor = apply_sync(&app, &client, &sync, cursor).await;
            }
            "events.snapshot" => {
                // The gap was too large: rebuild the projection from bounded pages.
                cursor = hydrate(&app, &client, None).await.unwrap_or(cursor);
            }
            "events.reset" => {
                let after = daemon_client::seq_of(note.params.get("after_seq")).unwrap_or(cursor);
                cursor = hydrate(&app, &client, Some(after)).await.unwrap_or(cursor);
            }
            "events.error" => {
                let message = note
                    .params
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("subscription failed")
                    .to_owned();
                emit_bridge(
                    &app,
                    &BridgeEvent::Connection {
                        state: ConnectionState::Disconnected,
                        daemon: None,
                        reason: Some(message),
                        code: Some(start_code::CONNECTION_LOST),
                    },
                );
            }
            _ => {}
        }
    }
}

async fn apply_sync<R: Runtime>(
    app: &AppHandle<R>,
    client: &DaemonClient,
    sync: &Value,
    cursor: u64,
) -> u64 {
    let high_water = daemon_client::seq_of(sync.get("high_water")).unwrap_or(cursor);
    match sync.get("mode").and_then(Value::as_str) {
        Some("delta") => {
            let events: Vec<Value> = sync
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !events.is_empty() {
                crate::notifications::background_events(app, &events, cursor);
                emit_bridge(
                    app,
                    &BridgeEvent::Events {
                        events,
                        high_water,
                        reset: false,
                        replay: false,
                    },
                );
            }
            cursor.max(high_water)
        }
        Some("snapshot") => hydrate(app, client, None).await.unwrap_or(cursor),
        _ => cursor,
    }
}

// ---------------------------------------------------------------------------
// Event builders (pure, validated — one DCB event per UI command)
// ---------------------------------------------------------------------------

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn check_id(field: &str, value: &str) -> Result<(), CommandError> {
    if valid_id(value) {
        Ok(())
    } else {
        Err(err(
            "COMMAND.INVALID_ARGUMENT",
            format!("{field} must be 1-128 characters of [A-Za-z0-9._:-]"),
        ))
    }
}

fn event(event_type: &str, payload: Value, tags: &[(&str, &str)]) -> NewEvent {
    debug_assert!(daemon_client::valid_event_type(event_type));
    NewEvent {
        event_type: event_type.to_owned(),
        payload,
        tags: tags
            .iter()
            .filter(|(k, v)| daemon_client::valid_tag(k, v))
            .map(|(k, v)| Tag {
                key: (*k).to_owned(),
                value: (*v).to_owned(),
            })
            .collect(),
    }
}

pub fn completed_event(project_id: &str, completed: bool) -> Result<NewEvent, CommandError> {
    check_id("projectId", project_id)?;
    Ok(event(
        "PROJECT.COMPLETION.FLAGGED",
        // The daemon's projects table is keyed by `project_id`; the app's own projection reads
        // `projectId` (as on the daemon's other `PROJECT.*` events).
        json!({"project_id": project_id, "projectId": project_id, "completed": completed}),
        &[("project", project_id)],
    ))
}

pub fn task_focus_event(task_id: &str, project_id: &str) -> Result<NewEvent, CommandError> {
    check_id("taskId", task_id)?;
    check_id("projectId", project_id)?;
    Ok(event(
        "ORC.FOCUS.REQUESTED",
        json!({"taskId": task_id, "projectId": project_id}),
        &[("project", project_id), ("task", task_id)],
    ))
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

pub type Link<'a> = State<'a, Arc<DaemonLink>>;

/// Begin forwarding the event stream onto `tammad:events`.
#[tauri::command]
pub async fn daemon_attach<R: Runtime>(
    app: AppHandle<R>,
    link: Link<'_>,
) -> Result<DaemonInfo, CommandError> {
    link.attach(app).await
}

/// Gracefully stop a CLI-started daemon (after confirming if work is running) and relaunch
/// it owned by Tamma Desktop with a fresh capability session.
#[tauri::command]
pub async fn daemon_restart<R: Runtime>(
    app: AppHandle<R>,
    link: Link<'_>,
    confirmed: bool,
) -> Result<RestartOutcome, CommandError> {
    link.inner().restart_owned(&app, confirmed).await
}

/// The background service's version, state and uptime for Settings.
#[tauri::command]
pub async fn daemon_service_info(
    link: Link<'_>,
) -> Result<daemon_service::ServiceInfo, CommandError> {
    Ok(link.service_info().await)
}

#[tauri::command]
pub async fn set_project_completed(
    link: Link<'_>,
    project_id: String,
    completed: bool,
) -> Result<Receipt, CommandError> {
    link.submit(completed_event(&project_id, completed)?).await
}

#[tauri::command]
pub async fn task_focus(
    link: Link<'_>,
    task_id: String,
    project_id: String,
) -> Result<Receipt, CommandError> {
    link.submit(task_focus_event(&task_id, &project_id)?).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builders_produce_daemon_valid_events() {
        for e in [
            completed_event("p1", true).unwrap(),
            task_focus_event("TAM-66", "tamma-desktop").unwrap(),
        ] {
            assert!(
                daemon_client::valid_event_type(&e.event_type),
                "{}",
                e.event_type
            );
            assert!(e.payload.is_object());
            for t in &e.tags {
                assert!(daemon_client::valid_tag(&t.key, &t.value));
            }
        }
    }

    #[test]
    fn builders_reject_bad_input_without_echoing_it() {
        let err = completed_event("bad secret id", true).unwrap_err();
        assert!(!err.message.contains("secret"));
        assert!(task_focus_event("TAM 66", "tamma-desktop").is_err());
    }

    #[test]
    fn receipts_are_honest() {
        let ok = receipt_for("c1".into(), Ok(json!({})));
        assert_eq!(ok.state, ReceiptState::Committed);
        let lost = receipt_for("c2".into(), Err(ClientError::Closed));
        assert_eq!(lost.state, ReceiptState::Unknown);
        let denied = receipt_for(
            "c3".into(),
            Err(ClientError::Rpc(daemon_client::RpcError {
                code: daemon_client::RPC_CONFLICT,
                message: "consistency boundary changed".into(),
                data: None,
            })),
        );
        assert_eq!(denied.state, ReceiptState::Denied);
        assert_eq!(
            serde_json::to_value(&denied).unwrap(),
            json!({"commandId": "c3", "state": "denied", "reason": "consistency boundary changed"})
        );
    }

    #[test]
    fn bridge_events_use_namespaced_kinds() {
        let v = serde_json::to_value(BridgeEvent::Events {
            events: vec![json!({"seq": 1})],
            high_water: 1,
            reset: true,
            replay: true,
        })
        .unwrap();
        assert_eq!(v["kind"], "tammad.events");
        assert_eq!(v["highWater"], "1");
        assert_eq!(v["reset"], true);
        assert_eq!(v["replay"], true);
        let v = serde_json::to_value(BridgeEvent::Connection {
            state: ConnectionState::Draining,
            daemon: None,
            reason: None,
            code: None,
        })
        .unwrap();
        assert_eq!(v, json!({"kind": "tammad.connection", "state": "draining"}));
        let v = serde_json::to_value(disconnected_event(&ClientError::Closed)).unwrap();
        assert_eq!(v["code"], "START.CONNECTION_LOST");
    }

    #[test]
    fn hydrate_page_event_marks_all_full_replay_pages_as_replay() {
        let page1 =
            serde_json::to_value(hydrate_page_event(vec![json!({"seq": 1})], 1, true, true))
                .unwrap();
        assert_eq!(page1["reset"], true);
        assert_eq!(page1["replay"], true);

        let page2 =
            serde_json::to_value(hydrate_page_event(vec![json!({"seq": 2})], 2, true, false))
                .unwrap();
        assert_eq!(page2["reset"], false);
        assert_eq!(page2["replay"], true);

        let incremental =
            serde_json::to_value(hydrate_page_event(vec![json!({"seq": 3})], 3, false, true))
                .unwrap();
        assert_eq!(incremental["reset"], false);
        assert_eq!(incremental["replay"], false);
    }

    /// A fake `tammad` that is refused its data folder and exits before writing anything.
    #[cfg(unix)]
    #[test]
    fn early_exit_on_refused_folder_maps_to_folder_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "tamma-early-exit-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.join("data");
        let bin = dir.join("tammad");
        // argv: run --desktop-child --user-session-stdin --home <root> …
        std::fs::write(
            &bin,
            "#!/bin/sh\necho \"Error: cannot open store at $5: Operation not permitted (os error 1)\" >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        // A freshly written script can briefly be "text file busy" while other tests fork.
        let mut spawned = None;
        for _ in 0..20 {
            match spawn_tammad_bin(&bin, &root, &UserSessionSecret::generate()) {
                Ok(c) => {
                    spawned = Some(c);
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        let (mut child, tail, _link) = spawned.expect("fake service starts");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let exit = loop {
            if let Some(exit) = early_exit(&mut child, &tail) {
                break exit;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fake service never exited"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(exit.status, Some(1));

        let failure = classify_early_exit(&exit, &root);
        assert_eq!(failure.code, start_code::FOLDER_ACCESS);
        assert_eq!(failure.folder.as_deref(), Some(root.as_path()));
        // The detail (shown under Details, kept in status) carries neither stderr nor the folder.
        assert!(!failure.detail.contains(&root.display().to_string()));
        assert!(!failure.detail.contains("Operation not permitted"));
        assert!(failure.detail.contains("exit code 1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The service gets the read end of a pipe whose write end only the app holds: it reads
    /// end-of-file once the app lets go of it (as when the app exits, however it exits).
    #[cfg(unix)]
    #[test]
    fn the_service_sees_the_app_go_through_its_parent_pipe() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "tamma-parent-pipe-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("tammad");
        // Exits 0 once its pipe reports end-of-file; 3 if it was given none. It reads the pipe
        // through `/dev/fd`: dash (`/bin/sh` on Ubuntu) refuses `<&N` for N above 9 ("Bad fd
        // number"), and the pipe gets such a number when other tests hold descriptors.
        std::fs::write(
            &bin,
            "#!/bin/sh
[ -n \"$TAMMA_DESKTOP_PIPE_FD\" ] || exit 3
cat \"/dev/fd/$TAMMA_DESKTOP_PIPE_FD\" >/dev/null || exit 4
exit 0
",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut spawned = None;
        for _ in 0..20 {
            match spawn_tammad_bin(&bin, &dir.join("data"), &UserSessionSecret::generate()) {
                Ok(c) => {
                    spawned = Some(c);
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        let (mut child, _tail, link) = spawned.expect("fake service starts");
        std::thread::sleep(Duration::from_millis(300));
        let early = child.try_wait().unwrap();
        assert!(early.is_none(), "the app still holds its end: {early:?}");
        drop(link);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the service never saw the app go"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn early_exits_name_only_the_configured_folder() {
        let root = std::path::Path::new("/Volumes/External/tamma-data");
        let other = EarlyExit {
            status: Some(1),
            stderr: "open /Volumes/Elsewhere/repo: Permission denied (os error 13)".into(),
        };
        let failure = classify_early_exit(&other, root);
        assert_eq!(failure.code, start_code::FOLDER_ACCESS);
        assert_eq!(failure.folder, None, "a path from stderr is never shown");

        let crash = EarlyExit {
            status: None,
            stderr: "thread 'main' panicked at store.rs".into(),
        };
        let failure = classify_early_exit(&crash, root);
        assert_eq!(failure.code, start_code::UNKNOWN);
        assert_eq!(failure.folder, None);
        assert!(!failure.detail.contains("panicked"));
    }

    #[test]
    fn stderr_tail_keeps_only_the_last_bytes() {
        let data = vec![b'a'; STDERR_TAIL_BYTES * 3]
            .into_iter()
            .chain(b"END".iter().copied())
            .collect::<Vec<u8>>();
        let tail = StderrTail::drain(std::io::Cursor::new(data));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !tail.text().ends_with("END") {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(tail.text().len(), STDERR_TAIL_BYTES);
    }

    #[test]
    fn retry_while_owned_child_still_starts_is_a_timeout() {
        let refused =
            || ClientError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        // Retry after an autospawn timeout: nothing new launched, the earlier child is alive.
        assert_eq!(
            connect_failure_code(None, false, true, &refused()),
            start_code::TIMEOUT
        );
        // No owned child and nothing launched (autospawn off): not running.
        assert_eq!(
            connect_failure_code(None, false, false, &refused()),
            start_code::NOT_RUNNING
        );
    }

    #[test]
    fn start_failures_map_to_stable_codes() {
        let io = |kind| ClientError::Io(std::io::Error::from(kind));
        let launch = SpawnError {
            code: start_code::LAUNCH_FAILED,
            message: "failed".into(),
        };
        assert_eq!(
            start_failure_code(Some(&launch), false, &io(std::io::ErrorKind::NotFound)),
            start_code::LAUNCH_FAILED
        );
        assert_eq!(
            start_failure_code(None, false, &io(std::io::ErrorKind::ConnectionRefused)),
            start_code::NOT_RUNNING
        );
        assert_eq!(
            start_failure_code(None, true, &io(std::io::ErrorKind::NotFound)),
            start_code::TIMEOUT
        );
        assert_eq!(
            start_failure_code(None, false, &ClientError::Timeout),
            start_code::TIMEOUT
        );
        assert_eq!(
            start_failure_code(None, true, &ClientError::Endpoint("bad".into())),
            start_code::REFUSED
        );
        assert_eq!(
            start_failure_code(None, false, &ClientError::Closed),
            start_code::CONNECT_FAILED
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn relaunch_discovers_existing_service_and_only_quits_recorded_instance() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("relaunch").await;
        for (marker, count, stopped) in [
            ("stale", 2, false),
            ("current", 2, true),
            ("current", 0, true),
        ] {
            service.shutdown_seen.store(false, Ordering::SeqCst);
            service.activity.store(count, Ordering::SeqCst);
            std::fs::write(service.root.join("desktop-service"), marker).unwrap();
            let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
                .await
                .unwrap();
            let link = DaemonLink::default();
            let status = client.status().await.unwrap();
            let mut state = link.inner.lock().await;
            state.owned_instance = owned_instance(&service.root, &status, None);
            state.client = Some(client);
            drop(state);
            if stopped && count > 0 {
                assert_eq!(link.quit(false).await, Some(2));
                assert!(!service.shutdown_seen.load(Ordering::SeqCst));
                assert_eq!(link.quit(true).await, None);
            } else {
                assert_eq!(link.quit(false).await, None);
            }
            assert_eq!(service.shutdown_seen.load(Ordering::SeqCst), stopped);
        }
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// Quit never waits on a service that stopped answering: the activity check and the stop
    /// request each end by the budget, a child that ignored the request is ended at the deadline,
    /// and the app is told to exit.
    #[cfg(unix)]
    #[tokio::test]
    async fn quit_exits_within_its_budget_when_the_service_hangs() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("quit-hang").await;
        service.hang.store(true, Ordering::SeqCst);
        std::fs::write(service.root.join("desktop-service"), "current").unwrap();
        let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
            .await
            .unwrap();
        let status = client.status().await.unwrap();
        let link = DaemonLink::default();
        {
            let mut g = link.inner.lock().await;
            g.owned_instance = owned_instance(&service.root, &status, None);
            assert!(g.owned_instance.is_some());
            g.client = Some(client);
            // Stands in for the service process: it ignores the stop request.
            g.child = Some(
                std::process::Command::new("sleep")
                    .arg("600")
                    .spawn()
                    .unwrap(),
            );
        }
        let budget = Duration::from_millis(800);

        // Unconfirmed: the activity check gives up and asks the person (count unknown).
        let started = std::time::Instant::now();
        assert_eq!(link.quit_within(false, budget).await, Some(-1));
        assert!(started.elapsed() < Duration::from_secs(3));

        // Confirmed: no answer to the stop request, the child is ended, and the app exits.
        let started = std::time::Instant::now();
        assert_eq!(link.quit_within(true, budget).await, None);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        let g = link.inner.lock().await;
        assert!(g.child.is_none(), "the child was ended and reaped");
        assert!(g.exiting);
        drop(g);
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// Quit during an update install waits for the install instead of exiting midway, then exits.
    #[tokio::test(flavor = "multi_thread")]
    async fn quit_waits_for_an_update_being_installed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let link = Arc::new(DaemonLink::default());
        let installed = Arc::new(AtomicBool::new(false));
        let install = {
            let (link, installed) = (link.clone(), installed.clone());
            tokio::spawn(async move {
                link.install_when_ready(true, || {
                    std::thread::sleep(Duration::from_millis(1500));
                    installed.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
            })
        };
        while !link.installing() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            link.quit_within(true, Duration::from_millis(100)).await,
            None
        );
        assert!(
            installed.load(Ordering::SeqCst),
            "Quit returned before the install finished"
        );
        assert_eq!(install.await.unwrap(), Ok(None));
        assert!(!link.installing());
    }

    /// A startup or reconnect that holds the link past the budget does not keep the app open.
    #[tokio::test]
    async fn quit_exits_even_while_startup_holds_the_link() {
        let link = DaemonLink::default();
        let _startup = link.connecting.lock().await;
        let started = std::time::Instant::now();
        assert_eq!(
            link.quit_within(true, Duration::from_millis(300)).await,
            None
        );
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_prompts_before_draining_an_owned_service_and_skips_an_external_one() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("update").await;
        service.activity.store(2, Ordering::SeqCst);
        for (marker, owned) in [("stale", false), ("current", true)] {
            std::fs::write(service.root.join("desktop-service"), marker).unwrap();
            let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
                .await
                .unwrap();
            let link = DaemonLink::default();
            let mut g = link.inner.lock().await;
            g.owned_instance = owned_instance(&service.root, &client.status().await.unwrap(), None);
            g.client = Some(client);
            drop(g);
            if owned {
                assert_eq!(
                    link.install_when_ready(false, || panic!("installed before confirmation"))
                        .await,
                    Ok(Some(2))
                );
                assert!(!service.shutdown_seen.load(Ordering::SeqCst));
            }
            let mut installed = false;
            link.install_when_ready(owned, || {
                assert_eq!(service.shutdown_seen.load(Ordering::SeqCst), owned);
                installed = true;
                Ok(())
            })
            .await
            .unwrap();
            assert!(installed);
        }
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// End-to-end through the bridge's own submit path: a UI command becomes a
    /// committed DCB event that streams back as a delta.
    #[cfg(unix)]
    #[tokio::test]
    async fn ui_command_round_trips_through_a_live_socket() {
        let daemon = daemon_client::tests::mock::spawn("link").await;
        let (client, mut notes) = DaemonClient::connect(
            &daemon_client::discover_endpoint(&daemon.root).unwrap(),
            "0.1.0",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        let link = DaemonLink::default();
        link.inner.lock().await.client = Some(client.clone());

        let receipt = link
            .submit(completed_event("test", true).unwrap())
            .await
            .unwrap();
        assert_eq!(receipt.state, ReceiptState::Committed);
        let delta = tokio::time::timeout(Duration::from_secs(2), notes.recv())
            .await
            .unwrap()
            .unwrap();
        let ev = &delta.params["events"][0];
        assert_eq!(ev["type"], "PROJECT.COMPLETION.FLAGGED");
        assert_eq!(ev["command_id"], receipt.command_id.as_str());
        assert_eq!(ev["payload"]["completed"], true);
        assert_eq!(ev["tags"][0]["key"], "project");

        // After the daemon goes away, commands fail with a structured error.
        assert!(client.shutdown().await.unwrap());
        client.closed().await;
        let e = link
            .submit(completed_event("test", true).unwrap())
            .await
            .unwrap_err();
        assert_eq!(e.code, "DAEMON.NOT_CONNECTED");
        let _ = std::fs::remove_dir_all(&daemon.root);
    }

    /// The mock daemon above takes any event; a real one folds `PROJECT.*` events into its
    /// projects table and refuses one without `project_id`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_project_marked_completed_is_committed_by_a_real_daemon() {
        #[cfg(unix)]
        let home = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let home = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(home.path()).unwrap();
        let mut config = tammad::DaemonConfig::new(root);
        config.inject_tamma_mcp = false;
        let daemon = tammad::start(config).await.unwrap();
        let (client, _notes) = DaemonClient::connect(
            &daemon_client::discover_endpoint(home.path()).unwrap(),
            "0.1.0",
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let link = DaemonLink::default();
        link.inner.lock().await.client = Some(client.clone());

        // Marked completed, then not completed again: both are committed, in that order.
        for completed in [true, false] {
            let receipt = link
                .submit(completed_event("shop", completed).unwrap())
                .await
                .unwrap();
            assert_eq!(receipt.state, ReceiptState::Committed, "{receipt:?}");
        }
        let events = client.replay(0, 128).await.unwrap().events;
        let flagged: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "PROJECT.COMPLETION.FLAGGED")
            .collect();
        assert_eq!(flagged.len(), 2, "{events:?}");
        for (event, completed) in flagged.iter().zip([true, false]) {
            assert_eq!(event["payload"]["project_id"], "shop");
            assert_eq!(event["payload"]["projectId"], "shop");
            assert_eq!(event["payload"]["completed"], completed);
        }
        daemon.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_started_daemon_is_never_restarted_by_desktop() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("cli_restart").await;
        service.activity.store(2, Ordering::SeqCst);
        let (endpoint, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
            .await
            .unwrap();
        let info = info_for(&client, Some(&endpoint)).unwrap();
        assert!(
            !info.user_session_verified,
            "CLI-bootstrapped daemon without Desktop capability must report user_session_verified == false"
        );

        let link = DaemonLink::default();
        {
            let mut g = link.inner.lock().await;
            g.owned_instance = None; // Not owned by Desktop (CLI-started)
            g.client = Some(client);
            g.endpoint = Some(endpoint);
            // Desktop may never stop or replace a service it doesn't own...
            let refusal = DaemonLink::restart_refusal(&g).expect("unowned must be refused");
            assert_eq!(refusal.code, "DAEMON.NOT_OWNED");
            assert_eq!(
                refusal.message,
                "Tamma is running from the command line. Restart it there, or quit it and open Tamma again."
            );
            // ...nor one it believes it owns that never verified its session.
            g.owned_instance = Some("tammad".into());
            g.user_session_secret = Some(UserSessionSecret::generate());
            assert!(
                DaemonLink::restart_refusal(&g).is_some(),
                "unverified must be refused"
            );
            g.owned_instance = None;
            g.user_session_secret = None;
            assert!(!service.shutdown_seen.load(Ordering::SeqCst));
        }
        // With nothing connected there is nothing to take over.
        let idle = DaemonLink::default();
        assert!(DaemonLink::restart_refusal(&*idle.inner.lock().await).is_none());

        // Unconfirmed restart while active work is running must NOT stop the daemon.
        {
            let mut g = link.inner.lock().await;
            let active = DaemonLink::stop_current_for_restart(&mut g, &service.root, false)
                .await
                .unwrap();
            assert_eq!(active, Some(2));
            assert!(!service.shutdown_seen.load(Ordering::SeqCst));
            assert!(g.client.is_some());
        }

        // Confirmed restart gracefully stops the CLI-started daemon and clears state for relaunch.
        {
            let mut g = link.inner.lock().await;
            let active = DaemonLink::stop_current_for_restart(&mut g, &service.root, true)
                .await
                .unwrap();
            assert_eq!(active, None);
            assert!(service.shutdown_seen.load(Ordering::SeqCst));
            assert!(g.client.is_none());
            assert!(g.restarting);
        }
        let _ = std::fs::remove_dir_all(service.root);
    }

    #[test]
    fn automatic_restarts_back_off_and_stop_at_the_limit() {
        let t0 = std::time::Instant::now();
        let mut policy = RestartPolicy::default();
        assert_eq!(policy.next(t0), Some(Duration::from_secs(1)));
        assert_eq!(
            policy.next(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            policy.next(t0 + Duration::from_secs(10)),
            Some(Duration::from_secs(30))
        );
        // A fourth loss within five minutes: no more automatic restarts.
        assert_eq!(policy.next(t0 + Duration::from_secs(60)), None);
        assert_eq!(policy.next(t0 + Duration::from_secs(200)), None);
        // Once the first restart is older than the window, one more is allowed.
        assert_eq!(
            policy.next(t0 + RESTART_WINDOW + Duration::from_secs(1)),
            Some(Duration::from_secs(30))
        );
        // The person starting Tamma again starts the count over.
        policy.reset();
        assert_eq!(
            policy.next(t0 + RESTART_WINDOW + Duration::from_secs(2)),
            Some(Duration::from_secs(1))
        );
    }

    #[tokio::test]
    async fn a_lost_service_restarts_with_backoff_then_shows_stopped() {
        let link = DaemonLink::default();
        let t0 = std::time::Instant::now();
        let mut g = link.inner.lock().await;
        for (at, delay) in [(0, 1), (5, 5), (40, 30)] {
            assert_eq!(
                link.plan_restart(&mut g, 0, t0 + Duration::from_secs(at)),
                RestartPlan::After(Duration::from_secs(delay))
            );
            // Only one restart is planned at a time.
            assert_eq!(
                link.plan_restart(&mut g, 0, t0 + Duration::from_secs(at)),
                RestartPlan::Skip
            );
            link.recovery_lock().pending = false;
        }
        assert_eq!(
            link.plan_restart(&mut g, 0, t0 + Duration::from_secs(90)),
            RestartPlan::Stop
        );
        drop(g);
        let status = link.current().await;
        assert_eq!(status.phase, LinkPhase::Stopped);
        assert_eq!(status.error_code, Some(start_code::STOPPED));
        assert!(!status.connected);
    }

    #[tokio::test]
    async fn nothing_restarts_while_quitting() {
        use std::sync::atomic::Ordering;
        let link = DaemonLink::default();
        let now = std::time::Instant::now();
        let mut g = link.inner.lock().await;
        link.quit_requested.store(true, Ordering::SeqCst);
        assert_eq!(
            link.plan_restart(&mut g, 0, now),
            RestartPlan::Skip,
            "quit prompt open"
        );
        link.quit_requested.store(false, Ordering::SeqCst);
        g.exiting = true;
        assert_eq!(
            link.plan_restart(&mut g, 0, now),
            RestartPlan::Skip,
            "exiting"
        );
        g.exiting = false;
        // A recovery the person or Quit already took over plans nothing.
        link.cancel_recovery();
        assert_eq!(
            link.plan_restart(&mut g, 0, now),
            RestartPlan::Skip,
            "stale generation"
        );
        // None of these counted toward the limit.
        assert!(g.restart_policy.recent.is_empty());
        assert!(!link.recovery().pending);
    }

    /// The quit prompt blocks automatic restarts until the person cancels it; a decided exit
    /// blocks them for good.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_quit_prompt_blocks_restarts_until_cancelled() {
        let link = DaemonLink::default();
        // Stands in for a service this app launched that it can't reach: Tamma can't check
        // for work, so it asks.
        let sleeper = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap();
        let pid = sleeper.id();
        link.inner.lock().await.child = Some(sleeper);
        assert_eq!(
            link.quit_within(false, Duration::from_secs(2)).await,
            Some(-1)
        );
        assert!(link.quit_blocked());
        {
            let mut g = link.inner.lock().await;
            assert!(!g.exiting);
            let generation = link.recovery().generation;
            assert_eq!(
                link.plan_restart(&mut g, generation, std::time::Instant::now()),
                RestartPlan::Skip
            );
        }
        link.quit_dismissed();
        assert!(!link.quit_blocked());

        // Confirmed: the app exits and a later Cancel does not lift the block.
        assert_eq!(link.quit_within(true, Duration::from_secs(1)).await, None);
        link.quit_dismissed();
        assert!(link.quit_blocked());
        let g = link.inner.lock().await;
        assert!(g.child.is_none(), "child {pid} was ended and reaped");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_second_quit_request_confirms_the_pending_prompt() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("quit-twice").await;
        service.activity.store(2, Ordering::SeqCst);
        std::fs::write(service.root.join("desktop-service"), "current").unwrap();
        let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
            .await
            .unwrap();
        let status = client.status().await.unwrap();
        let link = DaemonLink::default();
        {
            let mut g = link.inner.lock().await;
            g.owned_instance = owned_instance(&service.root, &status, None);
            g.client = Some(client);
        }
        assert_eq!(link.quit(false).await, Some(2));
        assert!(link.quit_prompt_open());
        assert!(!service.shutdown_seen.load(Ordering::SeqCst));
        // A repeat OS request arrives with no UI choice, while the WebView may be stuck.
        let exited = tokio::time::timeout(Duration::from_secs(2), link.quit(false))
            .await
            .expect("repeat quit waited for the WebView");
        assert_eq!(exited, None);
        assert!(service.shutdown_seen.load(Ordering::SeqCst));
        assert!(!link.quit_prompt_open());
        assert!(link.inner.lock().await.exiting);
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// Not connected and the service this app launched has exited: nothing to protect, so Quit
    /// exits at once, without asking and without waiting for a record the dead service left.
    #[cfg(unix)]
    #[tokio::test]
    async fn quit_without_a_live_service_exits_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        std::fs::write(&pid_file, b"stale").unwrap();
        let link = DaemonLink::default();
        {
            let mut g = link.inner.lock().await;
            g.child = Some(exited_process().await);
            g.owned_instance = Some("lost".into());
            g.publication = Some((pid_file, b"stale".to_vec()));
        }
        let started = std::time::Instant::now();
        assert_eq!(link.quit_within(false, Duration::from_secs(5)).await, None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(link.inner.lock().await.exiting);
    }

    /// A connection that already closed counts as no connection: with the launched service gone
    /// too, Quit exits without asking.
    #[cfg(unix)]
    #[tokio::test]
    async fn quit_with_a_closed_connection_and_an_exited_service_exits() {
        let service = daemon_client::tests::mock::spawn("quit-closed").await;
        std::fs::write(service.root.join("desktop-service"), "current").unwrap();
        let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
            .await
            .unwrap();
        let status = client.status().await.unwrap();
        let pid_file = service.root.join("daemon.pid");
        let link = DaemonLink::default();
        {
            let mut g = link.inner.lock().await;
            g.owned_instance = owned_instance(&service.root, &status, None);
            assert!(g.owned_instance.is_some());
            g.publication = Some((pid_file.clone(), std::fs::read(&pid_file).unwrap()));
            g.client = Some(client.clone());
            g.child = Some(exited_process().await);
        }
        assert!(client.shutdown().await.unwrap());
        client.closed().await;
        service
            .shutdown_seen
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let started = std::time::Instant::now();
        assert_eq!(link.quit_within(false, Duration::from_secs(5)).await, None);
        assert!(started.elapsed() < Duration::from_secs(2));
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// A service an earlier run of this app launched, now unreachable, still holds its lock:
    /// it may be running work, so Quit asks. Once its lock is released, Quit exits.
    #[cfg(unix)]
    #[tokio::test]
    async fn quit_asks_while_an_unreachable_owned_service_may_still_run() {
        use rustix::fs::{flock, FlockOperation};
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        std::fs::write(&pid_file, b"earlier").unwrap();
        let lock = std::fs::File::create(dir.path().join("daemon.lock")).unwrap();
        flock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();
        let link = DaemonLink::default();
        {
            let mut g = link.inner.lock().await;
            g.owned_instance = Some("earlier".into());
            g.publication = Some((pid_file, b"earlier".to_vec()));
        }
        assert_eq!(
            link.quit_within(false, Duration::from_secs(2)).await,
            Some(-1)
        );
        flock(&lock, FlockOperation::Unlock).unwrap();
        link.quit_dismissed();
        assert_eq!(link.quit_within(false, Duration::from_secs(2)).await, None);
    }

    /// The status bar's heartbeat path only reports: it never dials or starts a service, even
    /// with one listening.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_status_only_path_never_connects_or_starts_the_service() {
        let service = daemon_client::tests::mock::spawn("status-only").await;
        let link = DaemonLink::default();
        for _ in 0..3 {
            let status = link.current().await;
            assert!(!status.connected);
            assert_eq!(status.phase, LinkPhase::Disconnected);
        }
        {
            let g = link.inner.lock().await;
            assert!(g.client.is_none(), "never dialed");
            assert!(g.child.is_none(), "never started a service");
            assert!(g.restart_policy.recent.is_empty());
        }
        link.recovery_lock().pending = true;
        assert_eq!(link.current().await.phase, LinkPhase::Starting);
        // A live connection reads as connected.
        let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
            .await
            .unwrap();
        link.inner.lock().await.client = Some(client);
        let status = link.current().await;
        assert!(status.connected);
        assert_eq!(status.phase, LinkPhase::Connected);
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// A process that has already exited, standing in for a service that stopped.
    #[cfg(unix)]
    async fn exited_process() -> std::process::Child {
        let mut done = std::process::Command::new("true").spawn().unwrap();
        while done.try_wait().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        done
    }

    /// A temporary data folder and a fake `tammad` that records each start in `<root>/spawns`
    /// and exits at once (so a start fails fast). Never the person's own folder or service.
    #[cfg(unix)]
    fn fake_service(dir: &std::path::Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let root = dir.join("data");
        let bin = dir.join("tammad");
        // argv: run --desktop-child --user-session-stdin --home <root> …
        std::fs::write(&bin, "#!/bin/sh\necho started >> \"$5/spawns\"\nexit 1\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A freshly written script can briefly be "text file busy" while other tests fork: run
        // it once first, so the link's own starts never fail for that reason.
        let preflight = dir.join("preflight");
        std::fs::create_dir_all(&preflight).unwrap();
        for _ in 0..50 {
            let ran = std::process::Command::new(&bin)
                .args(["run", "--desktop-child", "--user-session-stdin", "--home"])
                .arg(&preflight)
                .status();
            if ran.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        (root, bin)
    }

    #[cfg(unix)]
    fn starts(root: &std::path::Path) -> usize {
        std::fs::read_to_string(root.join("spawns"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    #[cfg(unix)]
    fn test_link(root: &std::path::Path, bin: &std::path::Path) -> Arc<DaemonLink> {
        Arc::new(DaemonLink {
            seam: TestSeam {
                root: Some(root.to_path_buf()),
                tammad: Some(bin.to_path_buf()),
                terminate_grace: Some(Duration::from_millis(300)),
                lock_wait: Some(Duration::from_millis(300)),
                ..Default::default()
            },
            ..DaemonLink::default()
        })
    }

    /// The person's Reconnect while an automatic restart waits: the waiting restart is dropped
    /// (no extra start, no stale "starting"), and the next loss is planned afresh.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn reconnect_drops_a_planned_automatic_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let recovering = {
            let (link, handle) = (link.clone(), handle.clone());
            tokio::spawn(async move { link.recover(handle, 0).await })
        };
        while !link.recovery().pending {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(link.current().await.phase, LinkPhase::Starting);

        let status = link.ensure_connected(&handle).await;
        assert!(!status.connected);
        assert_eq!(
            status.phase,
            LinkPhase::Disconnected,
            "a failed attempt never reads as starting"
        );
        tokio::time::timeout(Duration::from_millis(500), recovering)
            .await
            .expect("the planned restart was dropped")
            .unwrap();
        assert!(!link.recovery().pending);
        // Past the planned restart's wait: only the person's Reconnect started the service.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(starts(&root), 1);

        // The next loss is planned from a fresh count, not skipped.
        let generation = link.recovery().generation;
        let mut g = link.inner.lock().await;
        assert_eq!(
            link.plan_restart(&mut g, generation, std::time::Instant::now()),
            RestartPlan::After(Duration::from_secs(1))
        );
    }

    /// While the quit prompt is open nothing restarts on its own, the person's Retry still works
    /// (and means they aren't quitting), and once the exit is decided nothing starts at all.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn nothing_starts_the_service_once_quit_or_exit_is_decided() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();

        link.quit_requested.store(true, Ordering::SeqCst);
        let generation = link.recovery().generation;
        assert!(!link.restart_after_loss(&handle, generation).await);
        tokio::time::timeout(
            Duration::from_secs(1),
            link.recover(handle.clone(), link.recovery().generation),
        )
        .await
        .expect("nothing planned while quitting");
        assert_eq!(starts(&root), 0);

        // Retry with a prompt left open: the person is not quitting.
        let _ = link.ensure_connected(&handle).await;
        assert!(!link.quit_blocked());
        assert_eq!(starts(&root), 1);

        // A decided exit: neither Retry nor Restart starts anything, and Cancel can't lift it.
        link.exit_decided.store(true, Ordering::SeqCst);
        let status = link.ensure_connected(&handle).await;
        assert!(!status.connected);
        assert_eq!(
            link.restart_owned(&handle, true).await.unwrap_err().code,
            "DAEMON.EXITING"
        );
        let generation = link.recovery().generation;
        assert!(!link.restart_after_loss(&handle, generation).await);
        link.quit_dismissed();
        assert!(link.quit_blocked());
        assert_eq!(starts(&root), 1);
    }

    /// `daemon_status` report-only (the heartbeat) never starts the service; without it (app
    /// start, Retry) it does.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn daemon_status_starts_the_service_only_when_not_report_only() {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        app.manage(BridgeState::default());
        app.manage(link);
        let handle = app.handle().clone();
        for _ in 0..3 {
            let status = ipc::daemon_status(
                handle.clone(),
                app.state::<BridgeState>(),
                app.state::<Arc<DaemonLink>>(),
                Some(true),
            )
            .await
            .unwrap();
            assert!(!status.connected);
        }
        assert_eq!(starts(&root), 0);
        let status = ipc::daemon_status(
            handle.clone(),
            app.state::<BridgeState>(),
            app.state::<Arc<DaemonLink>>(),
            None,
        )
        .await
        .unwrap();
        assert!(!status.connected);
        assert_eq!(starts(&root), 1);
    }

    /// A fake `tammad` that records its start and keeps running (it never answers).
    #[cfg(unix)]
    fn staying_service(dir: &std::path::Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("tammad-stays");
        std::fs::write(
            &bin,
            "#!/bin/sh\necho started >> \"$5/spawns\"\nexec sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        bin
    }

    /// The (generation, pending) pair changes as one: a plan made after a takeover is dropped,
    /// a takeover clears the plan before it, and a stale restart never touches a newer plan.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_takeover_and_a_plan_never_leave_a_restart_stuck_pending() {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let now = std::time::Instant::now();
        let mut g = link.inner.lock().await;

        // Quit (or Reconnect) cancels before the loss's plan runs: the late plan is dropped.
        let lost_in = link.recovery().generation;
        link.cancel_recovery();
        assert_eq!(link.plan_restart(&mut g, lost_in, now), RestartPlan::Skip);
        assert!(!link.recovery().pending);

        // A plan, then a cancel: nothing stays pending.
        let first = link.recovery().generation;
        assert_eq!(
            link.plan_restart(&mut g, first, now),
            RestartPlan::After(Duration::from_secs(1))
        );
        assert!(link.recovery().pending);
        link.cancel_recovery();
        assert!(!link.recovery().pending);

        // A newer plan survives the stale restart of the older generation.
        let second = link.recovery().generation;
        assert_eq!(
            link.plan_restart(&mut g, second, now),
            RestartPlan::After(Duration::from_secs(5))
        );
        drop(g);
        assert!(!link.restart_after_loss(&handle, first).await);
        assert!(link.recovery().pending, "the newer plan is untouched");
        assert_eq!(link.current().await.phase, LinkPhase::Starting);
        link.cancel_recovery();
        assert_eq!(link.current().await.phase, LinkPhase::Disconnected);

        // A Quit that already raised its flag is seen by the plan itself.
        link.quit_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let third = link.recovery().generation;
        let mut g = link.inner.lock().await;
        assert_eq!(link.plan_restart(&mut g, third, now), RestartPlan::Skip);
        assert!(!link.recovery().pending);
    }

    /// The person's Restart starts the count of automatic restarts over and means they are not
    /// quitting.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn restart_resets_the_restart_count_and_the_quit_block() {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        {
            let mut g = link.inner.lock().await;
            let now = std::time::Instant::now();
            for _ in 0..RESTART_LIMIT {
                assert!(g.restart_policy.next(now).is_some());
            }
            assert_eq!(g.restart_policy.next(now), None);
        }
        link.quit_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let before = link.recovery().generation;
        // The fake service exits at once, so the restart fails, but it ran.
        let outcome = link.restart_owned(&handle, true).await;
        assert_eq!(outcome.unwrap_err().code, "DAEMON.RESTART_FAILED");
        assert_eq!(starts(&root), 1);
        assert!(!link.quit_blocked());
        assert_ne!(link.recovery().generation, before);
        assert!(link.inner.lock().await.restart_policy.recent.is_empty());
    }

    /// A fresh page attaching clears a quit prompt it can't show, unless the exit is decided.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn attach_clears_the_quit_block_unless_the_exit_is_decided() {
        use std::sync::atomic::Ordering;
        let link = DaemonLink::default();
        let app = tauri::test::mock_app();
        link.quit_requested.store(true, Ordering::SeqCst);
        assert!(
            link.attach(app.handle().clone()).await.is_err(),
            "not connected"
        );
        assert!(!link.quit_blocked());

        link.quit_requested.store(true, Ordering::SeqCst);
        link.exit_decided.store(true, Ordering::SeqCst);
        let _ = link.attach(app.handle().clone()).await;
        assert!(link.quit_blocked());
    }

    /// Quit while a start waits for the previous service's lock: the wait ends and nothing
    /// starts.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn quit_during_the_lock_wait_starts_nothing() {
        use rustix::fs::{flock, FlockOperation};
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        std::fs::create_dir_all(&root).unwrap();
        let lock = std::fs::File::create(root.join("daemon.lock")).unwrap();
        flock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let connecting = {
            let (link, handle) = (link.clone(), app.handle().clone());
            tokio::spawn(async move { link.ensure_connected(&handle).await })
        };
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!connecting.is_finished(), "waiting for the lock");
        link.quit_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let status = tokio::time::timeout(Duration::from_secs(2), connecting)
            .await
            .expect("Quit ended the wait")
            .unwrap();
        assert!(!status.connected);
        assert_eq!(starts(&root), 0);
    }

    /// Quit while a just-started service is awaited (start or Restart): the wait ends at once
    /// and Quit takes the service over.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn quit_during_the_startup_wait_ends_it() {
        use std::sync::atomic::Ordering;
        for restart in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (root, _) = fake_service(dir.path());
            let bin = staying_service(dir.path());
            let link = test_link(&root, &bin);
            let app = tauri::test::mock_app();
            let started = std::time::Instant::now();
            let waiting = {
                let (link, handle) = (link.clone(), app.handle().clone());
                tokio::spawn(async move {
                    if restart {
                        let _ = link.restart_owned(&handle, true).await;
                    } else {
                        let _ = link.ensure_connected(&handle).await;
                    }
                })
            };
            while starts(&root) == 0 {
                assert!(started.elapsed() < Duration::from_secs(3), "never started");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            link.quit_requested.store(true, Ordering::SeqCst);
            tokio::time::timeout(Duration::from_secs(2), waiting)
                .await
                .expect("Quit ended the startup wait")
                .unwrap();
            assert!(started.elapsed() < AUTOSPAWN_WAIT, "restart {restart}");
            assert_eq!(starts(&root), 1);
            // Quit ends the service it took over.
            assert_eq!(link.quit_within(true, Duration::from_secs(1)).await, None);
            assert!(link.inner.lock().await.child.is_none());
        }
    }

    /// Restart with a service this app launched still running but unreachable: it asks first
    /// (work may be running), then ends that service before starting another, never both.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn restart_ends_an_unreachable_service_before_starting_another() {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let unreachable = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap();
        let pid = libc::pid_t::try_from(unreachable.id()).unwrap();
        link.inner.lock().await.child = Some(unreachable);

        assert_eq!(
            link.restart_owned(&handle, false).await.unwrap(),
            RestartOutcome::NeedsConfirm { active_count: -1 }
        );
        assert_eq!(starts(&root), 0);
        assert!(link.inner.lock().await.child.is_some(), "still running");

        // Confirmed: the old service is ended and reaped, then one new one starts.
        let _ = link.restart_owned(&handle, true).await;
        // SAFETY: probes (signal 0) a pid this test started and that was reaped.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "the old service ended");
        assert_eq!(starts(&root), 1);
    }

    /// A wake-up that isn't a takeover keeps the planned restart waiting; a real takeover right
    /// after still ends it at once.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_spurious_wake_keeps_waiting_and_a_takeover_still_ends_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let generation = link.recovery().generation;
        let recovering = {
            let (link, handle) = (link.clone(), app.handle().clone());
            tokio::spawn(async move { link.recover(handle, generation).await })
        };
        while !link.recovery().pending {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Woken without a takeover: still planned.
        link.restart_cancel.notify_waiters();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!recovering.is_finished());
        assert!(link.recovery().pending);
        // The takeover right after is not missed.
        link.cancel_recovery();
        tokio::time::timeout(Duration::from_millis(300), recovering)
            .await
            .expect("the takeover ended the planned restart")
            .unwrap();
        assert!(!link.recovery().pending);
        assert_eq!(starts(&root), 0);
    }

    /// The person dismisses an earlier prompt while Quit still waits on the service: the prompt
    /// Quit then opens holds automatic restarts again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_opened_after_a_mid_flight_dismissal_holds_restarts() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("quit-dismissed").await;
        service.hang.store(true, Ordering::SeqCst);
        std::fs::write(service.root.join("desktop-service"), "current").unwrap();
        let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, None)
            .await
            .unwrap();
        let status = client.status().await.unwrap();
        let link = DaemonLink::default();
        {
            let mut g = link.inner.lock().await;
            g.owned_instance = owned_instance(&service.root, &status, None);
            g.client = Some(client);
        }
        let (count, ()) = tokio::join!(link.quit_within(false, Duration::from_secs(1)), async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            link.quit_dismissed();
            assert!(!link.quit_blocked());
        });
        assert_eq!(count, Some(-1), "the service never answered");
        assert!(link.quit_blocked(), "the prompt now open holds restarts");
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// Restart with an unreachable service that ignores SIGTERM: it is ended (SIGKILL) and
    /// reaped within the grace period, and only then does one new service start.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn restart_ends_a_service_that_ignores_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        // An ignored signal stays ignored across `exec`.
        let stubborn = std::process::Command::new("sh")
            .args(["-c", "trap '' TERM; exec sleep 600"])
            .spawn()
            .unwrap();
        let pid = libc::pid_t::try_from(stubborn.id()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        {
            let mut g = link.inner.lock().await;
            g.child = Some(stubborn);
            g.owned_instance = Some("unreachable".into());
        }
        let started = std::time::Instant::now();
        let _ = link.restart_owned(&app.handle().clone(), true).await;
        // SAFETY: probes (signal 0) a pid this test started and that was reaped.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "ended despite SIGTERM");
        assert!(started.elapsed() < Duration::from_secs(4));
        assert_eq!(starts(&root), 1);
        assert!(
            link.inner.lock().await.owned_instance.is_none(),
            "what the app knew about the old service is gone with it"
        );
    }

    /// Restart while another service still holds the data folder's lock: it fails closed and
    /// starts nothing.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn restart_fails_closed_while_the_lock_is_still_held() {
        use rustix::fs::{flock, FlockOperation};
        let dir = tempfile::tempdir().unwrap();
        let (root, bin) = fake_service(dir.path());
        std::fs::create_dir_all(&root).unwrap();
        let lock = std::fs::File::create(root.join("daemon.lock")).unwrap();
        flock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();
        let link = test_link(&root, &bin);
        let app = tauri::test::mock_app();
        let outcome = link.restart_owned(&app.handle().clone(), true).await;
        assert_eq!(outcome.unwrap_err().code, "DAEMON.RESTART_FAILED");
        assert_eq!(starts(&root), 0);
        let g = link.inner.lock().await;
        assert_eq!(g.last_error_code, Some(start_code::RESTART_FAILED));
        assert!(!g.restarting);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn replaced_connection_watchdog_does_not_broadcast_connection_lost() {
        use crate::lifecycle::LifecycleState;
        use tauri::{Listener, Manager};

        let app = tauri::test::mock_app();
        app.manage(BridgeState::default());
        assert!(app
            .state::<BridgeState>()
            .apply(app.handle(), LifecycleEvent::BeginConnect)
            .is_some());
        assert!(app
            .state::<BridgeState>()
            .apply(app.handle(), LifecycleEvent::DaemonAttached)
            .is_some());
        assert_eq!(
            app.state::<BridgeState>().lifecycle(),
            LifecycleState::Ready
        );

        let (tx, rx) = std::sync::mpsc::channel::<Value>();
        app.listen(EVENT_CHANNEL, move |event| {
            if let Ok(v) = serde_json::from_str::<Value>(event.payload()) {
                let _ = tx.send(v);
            }
        });

        let link = Arc::new(DaemonLink::default());
        let (old, old_server) = tokio::io::duplex(1024);
        let (new, new_server) = tokio::io::duplex(1024);
        let old = DaemonClient::over(old).0;
        let new = DaemonClient::over(new).0;

        link.inner.lock().await.client = Some(old.clone());
        let old_watcher = link.spawn_watchdog(app.handle().clone(), old);

        link.inner.lock().await.client = Some(new.clone());
        let new_watcher = link.spawn_watchdog(app.handle().clone(), new);

        // Closing the superseded connection must leave the replacement live and emit nothing.
        drop(old_server);
        tokio::time::timeout(Duration::from_secs(5), old_watcher)
            .await
            .unwrap()
            .unwrap();
        let status = link.current().await;
        assert!(status.connected);
        assert_eq!(status.error_code, None);
        assert_eq!(
            app.state::<BridgeState>().lifecycle(),
            LifecycleState::Ready
        );
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), Vec::<Value>::new());

        // Closing the active replacement connection still reports loss honestly.
        drop(new_server);
        tokio::time::timeout(Duration::from_secs(5), new_watcher)
            .await
            .unwrap()
            .unwrap();
        let status = link.current().await;
        assert!(!status.connected);
        assert_eq!(status.error_code, Some(start_code::CONNECTION_LOST));
        assert_eq!(
            app.state::<BridgeState>().lifecycle(),
            LifecycleState::Detached
        );
        let emitted: Vec<_> = rx.try_iter().collect();
        assert!(
            emitted.iter().any(|e| {
                e["kind"] == "tammad.connection"
                    && e["state"] == "disconnected"
                    && e["code"] == start_code::CONNECTION_LOST
            }),
            "expected START.CONNECTION_LOST event, got {emitted:?}"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn failed_restart_reports_disconnected_and_preserves_restart_error() {
        use crate::lifecycle::LifecycleState;
        use rustix::fs::{flock, FlockOperation};
        use tauri::{Listener, Manager};

        let dir = tempfile::tempdir().unwrap();
        let (_, bin) = fake_service(dir.path());
        let service = daemon_client::tests::mock::spawn("failed-restart").await;
        let lock = std::fs::File::create(service.root.join("daemon.lock")).unwrap();
        flock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();

        let app = tauri::test::mock_app();
        app.manage(BridgeState::default());
        assert!(app
            .state::<BridgeState>()
            .apply(app.handle(), LifecycleEvent::BeginConnect)
            .is_some());
        assert!(app
            .state::<BridgeState>()
            .apply(app.handle(), LifecycleEvent::DaemonAttached)
            .is_some());

        let (tx, rx) = std::sync::mpsc::channel::<Value>();
        app.listen(EVENT_CHANNEL, move |event| {
            if let Ok(v) = serde_json::from_str::<Value>(event.payload()) {
                let _ = tx.send(v);
            }
        });

        let secret = UserSessionSecret::generate();
        let (_, old, _) =
            DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT, Some(secret.as_str()))
                .await
                .unwrap();
        let link = test_link(&service.root, &bin);
        {
            let mut g = link.inner.lock().await;
            g.client = Some(old.clone());
            g.owned_instance = Some("owned".into());
            g.user_session_secret = Some(secret);
        }
        let old_watcher = link.spawn_watchdog(app.handle().clone(), old);

        let outcome = link.restart_owned(&app.handle().clone(), true).await;
        assert_eq!(outcome.unwrap_err().code, "DAEMON.RESTART_FAILED");
        tokio::time::timeout(Duration::from_secs(5), old_watcher)
            .await
            .unwrap()
            .unwrap();

        let status = link.current().await;
        assert!(!status.connected);
        assert_eq!(status.error_code, Some(start_code::RESTART_FAILED));
        assert_eq!(
            app.state::<BridgeState>().lifecycle(),
            LifecycleState::Detached
        );
        let emitted: Vec<_> = rx.try_iter().collect();
        assert!(
            emitted.iter().any(|e| {
                e["kind"] == "tammad.connection"
                    && e["state"] == "disconnected"
                    && e["code"] == start_code::RESTART_FAILED
            }),
            "expected START.RESTART_FAILED disconnected event, got {emitted:?}"
        );
        assert!(
            !emitted
                .iter()
                .any(|e| e["code"] == start_code::CONNECTION_LOST),
            "stale watchdog must not emit START.CONNECTION_LOST after failed restart: {emitted:?}"
        );
        let _ = std::fs::remove_dir_all(&service.root);
    }

    #[test]
    fn find_tammad_in_skips_debug_metadata_and_non_executable_files() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("bundle");
        let path_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();

        let exe_name = if cfg!(windows) {
            "tammad.exe"
        } else {
            "tammad"
        };
        let path_daemon = path_dir.join(exe_name);
        std::fs::write(&path_daemon, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path_daemon, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        // Bundled debug metadata (`tammad-*.d`) must never shadow the executable daemon on PATH.
        let metadata = bundle.join("tammad-fixture-target.d");
        std::fs::write(&metadata, b"build dependency metadata").unwrap();
        assert_eq!(
            find_tammad_in(Some(&bundle), Some(path_dir.as_os_str())),
            Some(path_daemon.clone())
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Even if a permissive filesystem marks `.d` executable, metadata is still skipped.
            std::fs::set_permissions(&metadata, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                find_tammad_in(Some(&bundle), Some(path_dir.as_os_str())),
                Some(path_daemon.clone())
            );

            // A non-executable sidecar without an extension also falls back to PATH.
            let sidecar = bundle.join("tammad-fixture-target");
            std::fs::write(&sidecar, b"#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                find_tammad_in(Some(&bundle), Some(path_dir.as_os_str())),
                Some(path_daemon.clone())
            );

            // Once executable, the bundled target-triple sidecar takes precedence over PATH.
            std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                find_tammad_in(Some(&bundle), Some(path_dir.as_os_str())),
                Some(sidecar)
            );
        }

        #[cfg(windows)]
        {
            let sidecar = bundle.join("tammad-fixture-target.exe");
            std::fs::write(&sidecar, b"mz").unwrap();
            assert_eq!(
                find_tammad_in(Some(&bundle), Some(path_dir.as_os_str())),
                Some(sidecar)
            );
        }

        // An executable direct bundled binary takes precedence over the sidecar and PATH.
        let direct = bundle.join(exe_name);
        std::fs::write(&direct, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&direct, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(
            find_tammad_in(Some(&bundle), Some(path_dir.as_os_str())),
            Some(direct)
        );
    }

    /// Smoke test against a REAL running `tammad`:
    /// `TAMMA_DESKTOP_LIVE_HOME=<state root> cargo test -- --ignored real_tammad`
    /// (set `TAMMA_DESKTOP_LIVE_SHUTDOWN=1` to also exercise the confirmed drain). CI runs it
    /// through `scripts/ci/real-tammad-smoke.sh`, which starts the daemon.
    #[tokio::test]
    #[ignore = "needs a running tammad; set TAMMA_DESKTOP_LIVE_HOME"]
    async fn real_tammad_smoke() {
        // Asked for by name, it never passes without having talked to a daemon.
        let home = std::env::var_os("TAMMA_DESKTOP_LIVE_HOME")
            .expect("set TAMMA_DESKTOP_LIVE_HOME to the state root of a running tammad");
        let root = PathBuf::from(home);
        let endpoint = daemon_client::discover_endpoint(&root).expect("endpoint");
        let (client, mut notes) = DaemonClient::connect(&endpoint, "0.1.0", Duration::from_secs(3))
            .await
            .expect("hello");
        let ack = client.ack().unwrap();
        assert_eq!(ack.server.name, "tammad");
        assert_eq!(client.ping().await.unwrap()["pong"], true);
        let head = daemon_client::seq_of(client.status().await.unwrap().get("head")).unwrap();
        let sub = client
            .subscribe(head, Some(&ack.store_id))
            .await
            .expect("subscribe");
        assert!(sub["subscription_id"].as_u64().is_some());
        let link = DaemonLink::default();
        link.inner.lock().await.client = Some(client.clone());
        {
            let e = completed_event("smoke", true).unwrap();
            let r = link.submit(e).await.unwrap();
            assert_eq!(r.state, ReceiptState::Committed, "{r:?}");
        }
        let delta = tokio::time::timeout(Duration::from_secs(3), notes.recv())
            .await
            .expect("delta in time")
            .expect("delta");
        assert_eq!(delta.method, "events.delta");
        assert_eq!(
            delta.params["events"][0]["type"],
            "PROJECT.COMPLETION.FLAGGED"
        );
        let page = client.replay(head, 128).await.unwrap();
        assert!(!page.events.is_empty());
        if std::env::var_os("TAMMA_DESKTOP_LIVE_SHUTDOWN").is_some() {
            assert!(client.shutdown().await.unwrap());
            tokio::time::timeout(Duration::from_secs(10), client.closed())
                .await
                .expect("daemon closed after drain");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn scrub_macos_tcc_tmpdir_replaces_volumes_and_preserves_local_dirs() {
        let home = std::path::Path::new("/home/example");

        let mut cmd = tamma_core::process::Cmd::new("true");
        let source = scrub_macos_tcc_tmpdir(
            &mut cmd,
            Some(std::ffi::OsStr::new("/Volumes/Big/tmp-exact-numbers")),
            Some(home),
            None,
        );
        assert_eq!(source, Some("darwin_user_temp_dir"));
        let tmpdir = cmd
            .get_envs()
            .find_map(|(k, v)| (k == "TMPDIR").then_some(v.map(std::path::PathBuf::from)))
            .flatten()
            .expect("TCC-protected TMPDIR must be overridden on spawned tammad");
        assert!(
            tmpdir.is_absolute(),
            "replacement must be absolute: {tmpdir:?}"
        );
        assert!(
            !tamma_core::paths::is_macos_tcc_protected_tmpdir(&tmpdir, Some(home)),
            "replacement must not be TCC-protected: {tmpdir:?}"
        );
        let handoff = cmd
            .get_envs()
            .find_map(|(k, v)| {
                (k == tamma_core::paths::TMPDIR_REPLACED_SOURCE_ENV)
                    .then_some(v.and_then(|s| s.to_str()))
            })
            .flatten();
        assert_eq!(
            handoff,
            Some("darwin_user_temp_dir"),
            "Desktop must forward the replacement source so tammad logs it to tammad.jsonl"
        );

        let mut opted_out = tamma_core::process::Cmd::new("true");
        assert_eq!(
            scrub_macos_tcc_tmpdir(
                &mut opted_out,
                Some(std::ffi::OsStr::new("/Volumes/Big/tmp-exact-numbers")),
                Some(home),
                Some(std::ffi::OsStr::new("1")),
            ),
            None
        );
        assert!(
            opted_out.get_envs().all(|(k, _)| k != "TMPDIR"),
            "TAMMA_KEEP_TMPDIR=1 must preserve TMPDIR unchanged"
        );
        assert!(
            opted_out
                .get_envs()
                .any(|(k, v)| k == tamma_core::paths::TMPDIR_REPLACED_SOURCE_ENV && v.is_none()),
            "handoff env must be cleared when TMPDIR is not replaced"
        );

        let mut safe_cmd = tamma_core::process::Cmd::new("true");
        assert_eq!(
            scrub_macos_tcc_tmpdir(
                &mut safe_cmd,
                Some(std::ffi::OsStr::new("/var/folders/5q/abc/T/")),
                Some(home),
                None,
            ),
            None
        );
        assert!(
            safe_cmd.get_envs().all(|(k, _)| k != "TMPDIR"),
            "non-TCC TMPDIR should be preserved unchanged"
        );
        assert!(
            safe_cmd
                .get_envs()
                .any(|(k, v)| k == tamma_core::paths::TMPDIR_REPLACED_SOURCE_ENV && v.is_none()),
            "handoff env must be cleared when TMPDIR is already local"
        );
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[path = "host_command_tests.rs"]
mod host_command_tests;

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[path = "daemon_stream_tests.rs"]
mod stream_tests;
