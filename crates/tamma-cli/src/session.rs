//! Daemon discovery, authenticated attach and automatic bootstrap (design §3).
//!
//! 1. Resolve the state root (`--home` → `$TAMMA_HOME` → `~/.tamma`).
//! 2. Read `daemon.pid` attach metadata and connect to its endpoint (Unix socket / Named Pipe;
//!    the OS enforces same-user access), then negotiate `daemon.hello`.
//! 3. If nothing answers and bootstrap is allowed, spawn the daemon directly (never through a
//!    shell) from the same installation and wait with bounded backoff for a successful
//!    handshake.
//!
//! Concurrent cold starts are serialised twice: clients first take an OS advisory lock on
//! `<root>/bootstrap.lock` (released by the kernel if a launcher crashes, so it can never go
//! stale), and every client that waited for it re-probes the endpoint before spawning. The
//! daemon's own single-instance lock is the final arbiter: a losing spawn simply attaches and
//! exits, so clients always converge on exactly one daemon and one database writer.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use tamma_core::StateRoot;
use tammad::lock::{read_pid_info, PidInfo};
use tammad::{Client, ClientError};

use crate::exit::CliError;

/// Name this client reports in `daemon.hello`.
pub const CLIENT_NAME: &str = "tamma-cli";
/// Environment override for the daemon executable (must accept `run --home DIR`, like
/// `tammad`). By default the CLI re-executes itself as `tamma daemon run`.
pub const DAEMON_BIN_ENV: &str = "TAMMA_DAEMON_BIN";
/// Disables automatic bootstrap when set to a non-empty value other than `0`.
pub const NO_BOOTSTRAP_ENV: &str = "TAMMA_NO_BOOTSTRAP";
/// Default bootstrap deadline.
pub const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(10);
/// Environment override for the bootstrap deadline, in whole seconds (1 to 600). For slow
/// machines and test runs that start many daemons at once; unset or invalid means
/// [`BOOTSTRAP_TIMEOUT`].
pub const BOOTSTRAP_TIMEOUT_ENV: &str = "TAMMA_BOOTSTRAP_TIMEOUT_SECS";

/// How long a cold start may take before the CLI gives up (see [`BOOTSTRAP_TIMEOUT_ENV`]).
pub fn bootstrap_timeout() -> Duration {
    std::env::var(BOOTSTRAP_TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| (1..=600).contains(s))
        .map_or(BOOTSTRAP_TIMEOUT, Duration::from_secs)
}
/// Single-launcher lock file inside the state root.
pub const BOOTSTRAP_LOCK_FILE: &str = "bootstrap.lock";

/// Path of the single-launcher bootstrap lock for `root`.
pub fn bootstrap_lock_path(root: &StateRoot) -> PathBuf {
    root.path().join(BOOTSTRAP_LOCK_FILE)
}

/// Exclusive single-launcher lock; released on drop (or by the OS if the process dies).
#[derive(Debug)]
pub struct BootstrapLock {
    _file: File,
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

impl BootstrapLock {
    /// Waits (polling, abortable by dropping the future) for the bootstrap lock.
    pub async fn acquire(root: &StateRoot, timeout: Duration) -> Result<BootstrapLock, CliError> {
        let path = bootstrap_lock_path(root);
        let file = open_lock_file(&path).map_err(|e| {
            CliError::unavailable(format!(
                "cannot open bootstrap lock {}: {e}",
                path.display()
            ))
        })?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(BootstrapLock { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(CliError::unavailable(format!(
                        "cannot take bootstrap lock {}: {e}",
                        path.display()
                    )))
                }
            }
            if Instant::now() >= deadline {
                return Err(CliError::unavailable(format!(
                    "another tamma client has been starting tammad for over {}s (lock {})",
                    timeout.as_secs(),
                    path.display()
                )));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Version / protocol compatibility between this CLI and a live daemon.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Compatibility {
    pub client_version: String,
    pub daemon_version: String,
    pub client_protocol: String,
    pub daemon_protocol: String,
    /// Protocol majors agree (the handshake already enforces this; a mismatch never attaches).
    pub protocol_compatible: bool,
    /// Exact build match. A differing build with the same protocol major works, but is reported
    /// so a stale daemon left over from an upgrade is visible.
    pub version_match: bool,
}

impl Compatibility {
    pub fn check(info: &PidInfo) -> Self {
        let client = tamma_core::PROTOCOL_VERSION;
        Compatibility {
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            daemon_version: info.version.clone(),
            client_protocol: format!("{}.{}", client.major, client.minor),
            daemon_protocol: format!("{}.{}", info.protocol.major, info.protocol.minor),
            protocol_compatible: client.major == info.protocol.major,
            version_match: info.version == env!("CARGO_PKG_VERSION"),
        }
    }

    /// Actionable advice when the builds differ, `None` when they match.
    pub fn advice(&self) -> Option<String> {
        if self.version_match {
            return None;
        }
        Some(format!(
            "tammad {} is running but this tamma is {}; run `tamma daemon restart` to pick up \
             the installed daemon",
            self.daemon_version, self.client_version
        ))
    }
}

/// Resolves the state root from an explicit `--home`, then `$TAMMA_HOME`, then `~/.tamma`.
pub fn resolve_root(home: Option<PathBuf>) -> Result<StateRoot, CliError> {
    Ok(StateRoot::resolve_from(explicit_home(home))?)
}

/// `--home`, else `$TAMMA_HOME`; `None` means the default `~/.tamma`.
pub fn explicit_home(home: Option<PathBuf>) -> Option<PathBuf> {
    home.or_else(|| std::env::var_os(tamma_core::paths::TAMMA_HOME_ENV).map(PathBuf::from))
        .filter(|p| !p.as_os_str().is_empty())
}

/// `true` when the environment disables bootstrap.
pub fn bootstrap_disabled_by_env() -> bool {
    std::env::var(NO_BOOTSTRAP_ENV).is_ok_and(|v| !v.is_empty() && v != "0")
}

/// One negotiated daemon connection plus the metadata used to reach it.
#[derive(Debug)]
pub struct Session {
    pub client: Client,
    pub info: PidInfo,
    /// `true` when this invocation started the daemon.
    pub bootstrapped: bool,
}

/// Attempts a single attach without spawning anything.
pub async fn try_attach(root: &StateRoot) -> Result<Session, CliError> {
    try_attach_with_auth(root, None).await
}

/// Attempts a single attach with an optional user-session proof.
pub async fn try_attach_with_auth(
    root: &StateRoot,
    auth: Option<tamma_core::UserSessionAuth>,
) -> Result<Session, CliError> {
    let info = read_pid_info(root).ok_or_else(|| {
        CliError::unavailable(format!(
            "tammad is not running for {} (start it with `tamma daemon start`)",
            root.path().display()
        ))
    })?;
    let client = match auth {
        Some(auth) => Client::connect_with_user_session(&info.endpoint, CLIENT_NAME, auth).await,
        None => Client::connect_and_hello(&info.endpoint, CLIENT_NAME).await,
    }
    .map_err(|e| match e {
        ClientError::Rpc(_) => CliError::from(e),
        other => CliError::unavailable(format!("cannot reach tammad: {other}")),
    })?;
    Ok(Session {
        client,
        info,
        bootstrapped: false,
    })
}

/// Attaches, bootstrapping the daemon first when allowed and needed.
pub async fn connect(root: &StateRoot, bootstrap: bool) -> Result<Session, CliError> {
    connect_with_auth(root, bootstrap, None).await
}

async fn connect_with_auth(
    root: &StateRoot,
    bootstrap: bool,
    auth: Option<tamma_core::UserSessionAuth>,
) -> Result<Session, CliError> {
    match try_attach_with_auth(root, auth.clone()).await {
        Ok(s) => Ok(s),
        // A protocol mismatch is a real answer from a live daemon: never spawn a second one.
        Err(e) if !bootstrap || e.is_protocol_mismatch() => Err(e),
        Err(_) => self::bootstrap_with_auth(root, auth).await,
    }
}

/// Single-launcher cold start: take the bootstrap lock, re-probe (another client may have
/// won while we waited), and only then spawn and wait for the handshake.
pub async fn bootstrap(root: &StateRoot) -> Result<Session, CliError> {
    bootstrap_with_auth(root, None).await
}

async fn bootstrap_with_auth(
    root: &StateRoot,
    auth: Option<tamma_core::UserSessionAuth>,
) -> Result<Session, CliError> {
    let _lock = BootstrapLock::acquire(root, bootstrap_timeout() * 2).await?;
    match try_attach_with_auth(root, auth.clone()).await {
        Ok(s) => return Ok(s),
        Err(e) if e.is_protocol_mismatch() => return Err(e),
        Err(_) => {}
    }
    spawn_daemon(root)?;
    let mut session = wait_for_daemon_with_auth(root, bootstrap_timeout(), auth).await?;
    session.bootstrapped = true;
    Ok(session)
}

/// Spawns the daemon detached from this terminal. Its stdio goes nowhere: the daemon writes
/// its own redacted log under `<root>/logs/`.
pub fn spawn_daemon(root: &StateRoot) -> Result<(), CliError> {
    let mut cmd = daemon_command(root)?;
    detach(&mut cmd);
    cmd.spawn().map(drop).map_err(|e| {
        CliError::unavailable(format!(
            "failed to start tammad: {e} (daemon log: {})",
            root.log_path().display()
        ))
    })
}

/// The auto-started daemon's command line and environment.
fn daemon_command(root: &StateRoot) -> Result<Command, CliError> {
    let mut cmd = match std::env::var_os(DAEMON_BIN_ENV).filter(|v| !v.is_empty()) {
        Some(bin) => {
            let mut c = Command::new(bin);
            c.arg("run");
            c
        }
        None => {
            let exe = std::env::current_exe().map_err(executable_error)?;
            let mut c = Command::new(exe);
            c.args(["daemon", "run"]);
            c
        }
    };
    cmd.arg("--home")
        .arg(root.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove(NO_BOOTSTRAP_ENV);
    // "Normal sign-in" is each tool's default folder, whatever shell started the daemon.
    for (var, _) in tamma_core::tool_folders::TOOL_FOLDER_VARS {
        cmd.env_remove(var);
    }
    // A secret given to this command (`TAMMA_JEV_KEY`, `TAMMA_SEAT_JWT`) never outlives it in
    // the daemon's environment, or reaches its terminals and agents.
    for var in tamma_core::unattended::SECRET_ENV {
        cmd.env_remove(var);
    }
    Ok(cmd)
}

#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // A new process group keeps terminal Ctrl-C / job control from reaching the daemon.
    cmd.process_group(0);
}

#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    // Otherwise the daemon would inherit this command's stdout and stderr, and whoever reads
    // them (a pipe, a script) would wait until the daemon exits.
    tammad::win_std_handles::stop_implicit_inheritance();
}

#[cfg(not(any(unix, windows)))]
fn detach(_cmd: &mut Command) {}

/// Polls with bounded exponential backoff until the daemon answers `daemon.ping`.
pub async fn wait_for_daemon(root: &StateRoot, timeout: Duration) -> Result<Session, CliError> {
    wait_for_daemon_with_auth(root, timeout, None).await
}

async fn wait_for_daemon_with_auth(
    root: &StateRoot,
    timeout: Duration,
    auth: Option<tamma_core::UserSessionAuth>,
) -> Result<Session, CliError> {
    let deadline = Instant::now() + timeout;
    let mut delay = Duration::from_millis(10);
    loop {
        match try_attach_with_auth(root, auth.clone()).await {
            Ok(mut s) => {
                if s.client.call("daemon.ping", json!({})).await.is_ok() {
                    return Ok(s);
                }
            }
            Err(e) if e.is_protocol_mismatch() => return Err(e),
            Err(_) => {}
        }
        if Instant::now() >= deadline {
            return Err(CliError::unavailable(format!(
                "tammad did not become ready within {}s (daemon log: {})",
                timeout.as_secs(),
                root.log_path().display()
            )));
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(250));
    }
}

/// Waits until `daemon.pid` disappears (graceful drain finished).
pub async fn wait_for_stop(root: &StateRoot, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while read_pid_info(root).is_some() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    true
}

pub(super) fn executable_error(error: std::io::Error) -> CliError {
    CliError::unavailable(format!("cannot locate tamma binary: {error}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_auto_started_daemon_never_inherits_setup_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let cmd = daemon_command(&root).unwrap();
        let removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        for var in tamma_core::unattended::SECRET_ENV {
            assert!(removed.iter().any(|r| r == var), "{var} must be removed");
        }
    }
}
