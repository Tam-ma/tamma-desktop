//! Whether the `tammad` this app found is one it should keep, and replacing it when not.
//!
//! A service Tamma Desktop launched (`--desktop-child`) holds the per-launch user-session secret
//! of the app that launched it. Another app (a relaunch after a crash, or a new version after an
//! update) never has that secret: attached to such a service it is signed out of everything that
//! needs a user session, sees an old version's behaviour and the tool PATH of an app that is gone.
//! Since the service now exits with its app (`tammad::parent_watch`), one left behind is from an
//! older version or a lost app. Desktop replaces it instead of attaching:
//!
//! 1. Only a service Desktop launched is ever replaced: one that says so (`desktop_child`) or
//!    whose instance Desktop recorded in `desktop-service`. A service started on the command line
//!    or for unattended use is never touched.
//! 2. Never while another Desktop holding its session is connected (`desktop_sessions > 0`).
//! 3. It is asked to drain (`daemon.shutdown`); running work is interrupted and resumed by the
//!    next service's restart recovery. Only if it does not stop in time, and only when the pid is
//!    verifiably that service on this home (published pid, its state root and a `tammad`
//!    executable all agree), it is terminated.
//! 4. The new service is started only once the old one has released the state root lock.

use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::daemon_client::DaemonClient;

/// The build this app came from (`TAMMA_BUILD_ID` at compile time, as for `tammad`).
pub const APP_BUILD: Option<&str> = option_env!("TAMMA_BUILD_ID");
/// This app's version.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// How long an old service may drain after `daemon.shutdown` (its own drain is bounded at 15 s).
pub const RETIRE_DRAIN: Duration = Duration::from_secs(16);
/// How long a terminated service may take to exit before the next step.
const TERMINATE_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);

/// Why Desktop replaces the service it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleService {
    /// Another version of Tamma launched it (e.g. before an update).
    OtherVersion,
    /// Same version number, another build.
    OtherBuild,
    /// Same build, but the app that launched it is gone: nobody holds its user session.
    NoLiveSession,
}

/// Decides whether the service described by `status` (`daemon.status`) must be replaced.
/// `verified` is whether this app's hello carried the service's user session; `recorded` is
/// whether `desktop-service` names this exact instance (older services do not report
/// `desktop_child`).
pub fn stale_service(
    status: &Value,
    verified: bool,
    recorded: bool,
    app_version: &str,
    app_build: Option<&str>,
) -> Option<StaleService> {
    if verified {
        return None;
    }
    let launched_by_desktop = status["desktop_child"].as_bool() == Some(true) || recorded;
    if !launched_by_desktop {
        return None;
    }
    // Another Desktop holding its session is connected: never pull it out from under it.
    if status["desktop_sessions"].as_u64().is_some_and(|n| n > 0) {
        return None;
    }
    if status["version"].as_str() != Some(app_version) {
        return Some(StaleService::OtherVersion);
    }
    if let (Some(theirs), Some(ours)) = (status["build"].as_str(), app_build) {
        if theirs != ours {
            return Some(StaleService::OtherBuild);
        }
    }
    Some(StaleService::NoLiveSession)
}

/// Whether nothing holds the daemon's state root lock (`daemon.lock`) any more. On Unix this
/// probes the lock itself (released only when the old process is gone); elsewhere it falls back
/// to the published `daemon.pid`, which the holder removes just before it unlocks. The probe holds
/// the lock for an instant, so it is only used while this app is about to start the service
/// itself (under the link's connect lock), never from a read-only status query.
pub fn lock_released(root: &Path) -> bool {
    #[cfg(unix)]
    {
        use rustix::fs::{flock, FlockOperation};
        let Ok(file) = std::fs::File::open(root.join("daemon.lock")) else {
            return true;
        };
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                let _ = flock(&file, FlockOperation::Unlock);
                true
            }
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        !root.join("daemon.pid").exists()
    }
}

/// Waits until the state root lock is free or `deadline` passes.
pub async fn wait_lock_released(root: &Path, deadline: tokio::time::Instant) -> bool {
    loop {
        if lock_released(root) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The pid to terminate when every independent account of it agrees: `daemon.status` names it,
/// `daemon.pid` on this home publishes it, the service's own state root is this home, and the
/// process is a `tammad` executable (`process_name`, as `ps -o comm=` prints it).
pub fn verified_service_pid(
    canonical_root: &Path,
    status: &Value,
    published: &Value,
    process_name: &str,
) -> Option<u32> {
    let pid = u32::try_from(status["pid"].as_u64()?).ok()?;
    if pid <= 1 || published["pid"].as_u64() != Some(u64::from(pid)) {
        return None;
    }
    let their_root = status["state_root"].as_str()?;
    if Path::new(their_root) != canonical_root {
        return None;
    }
    let name = Path::new(process_name.trim()).file_name()?.to_str()?;
    let base = name.strip_suffix(".exe").unwrap_or(name);
    (base == "tammad" || base.starts_with("tammad-")).then_some(pid)
}

#[cfg(unix)]
fn process_name(pid: u32) -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[cfg(unix)]
fn send_signal(pid: u32, signal: libc::c_int) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: `kill` takes plain integers; `pid` is a verified positive pid (never 0 or -1,
    // which would address process groups).
    unsafe {
        libc::kill(pid, signal);
    }
}

/// The pid of the service on `root` if it is still verifiably that service.
fn own_service_pid(root: &Path, status: &Value) -> Option<u32> {
    let canonical = std::fs::canonicalize(root).ok()?;
    let published: Value =
        serde_json::from_slice(&std::fs::read(root.join("daemon.pid")).ok()?).ok()?;
    #[cfg(unix)]
    {
        let pid = u32::try_from(status["pid"].as_u64()?).ok()?;
        verified_service_pid(&canonical, status, &published, &process_name(pid)?)
    }
    #[cfg(not(unix))]
    {
        let _ = (canonical, status, published);
        None
    }
}

/// Asks the service behind `client` to drain and waits for the state root to be free. If it does
/// not stop in time it is terminated, but only when its pid is verifiably that service on this
/// home. Returns whether the state root is free for a new service.
pub async fn retire(root: &Path, client: &DaemonClient, status: &Value) -> bool {
    let deadline = tokio::time::Instant::now() + RETIRE_DRAIN;
    let _ = client.shutdown().await;
    let _ = tokio::time::timeout_at(deadline, client.closed()).await;
    if wait_lock_released(root, deadline).await {
        return true;
    }
    #[cfg(unix)]
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        let Some(pid) = own_service_pid(root, status) else {
            break;
        };
        eprintln!("Tamma: the previous background service did not stop; ending it");
        send_signal(pid, signal);
        if wait_lock_released(root, tokio::time::Instant::now() + TERMINATE_WAIT).await {
            return true;
        }
    }
    #[cfg(not(unix))]
    let _ = status;
    lock_released(root)
}

/// The background service as Settings shows it. Never carries a path or an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceInfo {
    /// A service holds this home's lock.
    pub running: bool,
    /// This app is connected to it.
    pub attached: bool,
    /// This app holds its user session (signed-in work and settings are available).
    pub session_live: bool,
    /// Tamma Desktop launched it (as opposed to the command line).
    pub launched_by_app: Option<bool>,
    pub version: Option<String>,
    pub app_version: String,
    /// Same version and (when both are known) same build as this app.
    pub matches_app: Option<bool>,
    pub uptime_ms: Option<u64>,
}

impl ServiceInfo {
    pub fn from_status(
        status: Option<&Value>,
        attached: bool,
        session_live: bool,
        lock_held: bool,
    ) -> Self {
        let version = status
            .and_then(|s| s["version"].as_str())
            .map(str::to_owned);
        let matches_app = status.map(|s| {
            s["version"].as_str() == Some(APP_VERSION)
                && match (s["build"].as_str(), APP_BUILD) {
                    (Some(theirs), Some(ours)) => theirs == ours,
                    _ => true,
                }
        });
        ServiceInfo {
            running: status.is_some() || lock_held,
            attached: attached && status.is_some(),
            session_live: attached && session_live,
            launched_by_app: status.and_then(|s| s["desktop_child"].as_bool()),
            version,
            app_version: APP_VERSION.to_owned(),
            matches_app,
            uptime_ms: status.and_then(|s| s["uptime_ms"].as_u64()),
        }
    }
}

/// The resolved (not yet canonical) home this app uses, as the daemon link resolves it.
pub fn home_root() -> Option<PathBuf> {
    let env = std::env::var("TAMMA_HOME").ok();
    crate::ipc::tamma_home(env.as_deref(), crate::daemon_link::user_home().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(extra: Value) -> Value {
        let mut s = json!({"pid": 4242, "version": "0.1.24", "state_root": "/home/dev/.tamma"});
        for (k, v) in extra.as_object().unwrap() {
            s[k] = v.clone();
        }
        s
    }

    #[test]
    fn keeps_a_service_this_app_holds_the_session_of() {
        let s = status(json!({"version": "0.1.21", "desktop_child": true}));
        assert_eq!(stale_service(&s, true, true, "0.1.24", None), None);
    }

    #[test]
    fn never_replaces_a_command_line_service() {
        // Reports itself as not Desktop's, and Desktop never recorded it.
        let s = status(json!({"version": "0.1.21", "desktop_child": false, "desktop_sessions": 0}));
        assert_eq!(stale_service(&s, false, false, "0.1.24", None), None);
        // An older service that reports nothing and that Desktop never recorded.
        let s = status(json!({"version": "0.1.21"}));
        assert_eq!(stale_service(&s, false, false, "0.1.24", None), None);
    }

    #[test]
    fn replaces_an_older_desktop_service_left_without_its_app() {
        // The v0.1.21 case: no `desktop_child` field, but Desktop recorded this instance.
        let s = status(json!({"version": "0.1.21"}));
        assert_eq!(
            stale_service(&s, false, true, "0.1.24", None),
            Some(StaleService::OtherVersion)
        );
        let s = status(json!({"version": "0.1.24", "desktop_child": true, "desktop_sessions": 0}));
        assert_eq!(
            stale_service(&s, false, false, "0.1.24", None),
            Some(StaleService::NoLiveSession)
        );
    }

    #[test]
    fn compares_builds_only_when_both_are_known() {
        let s = status(json!({"desktop_child": true, "desktop_sessions": 0, "build": "aaa"}));
        assert_eq!(
            stale_service(&s, false, false, "0.1.24", Some("bbb")),
            Some(StaleService::OtherBuild)
        );
        assert_eq!(
            stale_service(&s, false, false, "0.1.24", Some("aaa")),
            Some(StaleService::NoLiveSession)
        );
        let s = status(json!({"desktop_child": true, "desktop_sessions": 0, "build": null}));
        assert_eq!(
            stale_service(&s, false, false, "0.1.24", Some("bbb")),
            Some(StaleService::NoLiveSession)
        );
    }

    #[test]
    fn never_takes_a_service_another_desktop_is_using() {
        let s = status(json!({"version": "0.1.23", "desktop_child": true, "desktop_sessions": 1}));
        assert_eq!(stale_service(&s, false, true, "0.1.24", None), None);
    }

    #[test]
    fn terminates_only_a_pid_every_account_agrees_on() {
        let root = Path::new("/home/dev/.tamma");
        let s = status(json!({}));
        let published = json!({"pid": 4242});
        let mac = "/Applications/TammaDesktop.app/Contents/MacOS/tammad";
        assert_eq!(verified_service_pid(root, &s, &published, mac), Some(4242));
        assert_eq!(
            verified_service_pid(root, &s, &published, "tammad-aarch64-apple-darwin\n"),
            Some(4242)
        );
        // Another process now has that pid.
        assert_eq!(
            verified_service_pid(root, &s, &published, "/usr/bin/vim"),
            None
        );
        assert_eq!(verified_service_pid(root, &s, &published, ""), None);
        // The published pid is someone else's (the service was already replaced).
        assert_eq!(
            verified_service_pid(root, &s, &json!({"pid": 77}), mac),
            None
        );
        // The service serves another home.
        assert_eq!(
            verified_service_pid(Path::new("/home/dev/other"), &s, &published, mac),
            None
        );
        // Never a process group or init.
        for pid in [0, 1] {
            let s = status(json!({"pid": pid}));
            assert_eq!(
                verified_service_pid(root, &s, &json!({"pid": pid}), mac),
                None
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_probe_sees_a_holder_and_its_release() {
        use rustix::fs::{flock, FlockOperation};
        let dir = tempfile::tempdir().unwrap();
        assert!(lock_released(dir.path()), "no lock file: nothing runs");
        let held = std::fs::File::create(dir.path().join("daemon.lock")).unwrap();
        flock(&held, FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(!lock_released(dir.path()));
        drop(held);
        assert!(lock_released(dir.path()));
    }

    #[test]
    fn settings_info_carries_no_path_and_flags_a_mismatch() {
        let s = status(json!({"version": "0.1.21", "desktop_child": true, "uptime_ms": 7_200_000}));
        let info = ServiceInfo::from_status(Some(&s), true, false, true);
        assert!(info.running && info.attached && !info.session_live);
        assert_eq!(info.matches_app, Some(false));
        assert_eq!(info.launched_by_app, Some(true));
        assert_eq!(info.uptime_ms, Some(7_200_000));
        let wire = serde_json::to_string(&info).unwrap();
        assert!(!wire.contains("/home/dev"), "{wire}");
        assert!(!wire.contains("4242"), "{wire}");

        let none = ServiceInfo::from_status(None, false, false, true);
        assert!(none.running && !none.attached && !none.session_live);
        assert_eq!(none.version, None);
    }

    #[cfg(unix)]
    async fn real_service(desktop_child: bool) -> (tempfile::TempDir, tammad::RunningDaemon) {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let root = tamma_core::StateRoot::open(home.path()).unwrap();
        let mut config = tammad::DaemonConfig::new(root).with_desktop_child(desktop_child);
        config.inject_tamma_mcp = false;
        config.schedule_tick = None;
        let daemon = tammad::start(config).await.unwrap();
        (home, daemon)
    }

    #[cfg(unix)]
    async fn dial(home: &Path, secret: Option<&str>) -> std::sync::Arc<DaemonClient> {
        let endpoint = crate::daemon_client::discover_endpoint(home).unwrap();
        DaemonClient::connect_with_user_session(
            &endpoint,
            APP_VERSION,
            Duration::from_secs(5),
            secret,
        )
        .await
        .unwrap()
        .0
    }

    /// Against a real service: one Desktop launched and nobody holds the session of is retired
    /// and its lock released; one a Desktop is using, or one started on the command line, stays.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retires_only_a_desktop_service_nobody_holds() {
        // Launched by Desktop, and that Desktop is still connected: kept.
        let (home, daemon) = real_service(true).await;
        let _holder = dial(home.path(), Some(daemon.user_session_secret())).await;
        let client = dial(home.path(), None).await;
        let status = client.status().await.unwrap();
        assert_eq!(status["desktop_child"], true);
        assert_eq!(status["desktop_sessions"], 1);
        assert_eq!(
            stale_service(&status, false, false, APP_VERSION, APP_BUILD),
            None
        );
        daemon.shutdown().await;

        // Started on the command line: never replaced, even with no session at all.
        let (home, daemon) = real_service(false).await;
        let client = dial(home.path(), None).await;
        let status = client.status().await.unwrap();
        assert_eq!(status["desktop_child"], false);
        assert_eq!(
            stale_service(&status, false, false, APP_VERSION, APP_BUILD),
            None
        );
        daemon.shutdown().await;

        // Launched by a Desktop that is gone: drained, lock released, ready for a new one.
        let (home, daemon) = real_service(true).await;
        let client = dial(home.path(), None).await;
        assert!(!client.ack().unwrap().user_session_verified);
        let status = client.status().await.unwrap();
        assert_eq!(
            stale_service(&status, false, false, APP_VERSION, APP_BUILD),
            Some(StaleService::NoLiveSession)
        );
        assert!(!lock_released(home.path()));
        assert!(retire(home.path(), &client, &status).await);
        assert!(lock_released(home.path()));
        assert!(!home.path().join("daemon.pid").exists());
        daemon.wait().await;
    }
}
