//! Daemon discovery, authenticated attach and automatic bootstrap (design §3).
//!
//! 1. Resolve the state root (`--home` → `$TAMMA_HOME` → `~/.tamma`).
//! 2. Read `daemon.pid` attach metadata and connect to its endpoint (Unix socket / Named Pipe;
//!    the OS enforces same-user access), then negotiate `daemon.hello`.
//! 3. If nothing answers and bootstrap is allowed, spawn the daemon directly (never through a
//!    shell) from the same installation and wait with bounded backoff for a successful
//!    handshake. The daemon's own single-instance lock arbitrates concurrent cold starts: a
//!    losing spawn simply attaches and exits, so clients converge on one daemon.

use std::path::PathBuf;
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

/// Resolves the state root from an explicit `--home`, then `$TAMMA_HOME`, then `~/.tamma`.
pub fn resolve_root(home: Option<PathBuf>) -> Result<StateRoot, CliError> {
    let explicit =
        home.or_else(|| std::env::var_os(tamma_core::paths::TAMMA_HOME_ENV).map(PathBuf::from));
    Ok(StateRoot::resolve_from(explicit)?)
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
    let info = read_pid_info(root).ok_or_else(|| {
        CliError::unavailable(format!(
            "tammad is not running for {} (start it with `tamma daemon start`)",
            root.path().display()
        ))
    })?;
    let client = Client::connect_and_hello(&info.endpoint, CLIENT_NAME)
        .await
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
    match try_attach(root).await {
        Ok(s) => Ok(s),
        // A protocol mismatch is a real answer from a live daemon: never spawn a second one.
        Err(e) if !bootstrap || e.is_protocol_mismatch() => Err(e),
        Err(_) => {
            spawn_daemon(root)?;
            let mut session = wait_for_daemon(root, BOOTSTRAP_TIMEOUT).await?;
            session.bootstrapped = true;
            Ok(session)
        }
    }
}

/// Spawns the daemon detached from this terminal. Its stdio goes nowhere: the daemon writes
/// its own redacted log under `<root>/logs/`.
pub fn spawn_daemon(root: &StateRoot) -> Result<(), CliError> {
    let mut cmd = match std::env::var_os(DAEMON_BIN_ENV).filter(|v| !v.is_empty()) {
        Some(bin) => {
            let mut c = Command::new(bin);
            c.arg("run");
            c
        }
        None => {
            let exe = std::env::current_exe()
                .map_err(|e| CliError::unavailable(format!("cannot locate tamma binary: {e}")))?;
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
    detach(&mut cmd);
    cmd.spawn().map(drop).map_err(|e| {
        CliError::unavailable(format!(
            "failed to start tammad: {e} (daemon log: {})",
            root.log_path().display()
        ))
    })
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
}

#[cfg(not(any(unix, windows)))]
fn detach(_cmd: &mut Command) {}

/// Polls with bounded exponential backoff until the daemon answers `daemon.ping`.
pub async fn wait_for_daemon(root: &StateRoot, timeout: Duration) -> Result<Session, CliError> {
    let deadline = Instant::now() + timeout;
    let mut delay = Duration::from_millis(10);
    loop {
        match try_attach(root).await {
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
