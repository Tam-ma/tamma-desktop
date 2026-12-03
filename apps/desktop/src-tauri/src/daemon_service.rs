//! Whether the `tammad` this app found is one it should keep, and replacing it when not.
//!
//! A service Tamma Desktop launched (`--desktop-child`) holds the per-launch user-session secret
//! of the app that launched it. Another app (a relaunch after a crash, or a new version after an
//! update) never has that secret: attached to such a service it is signed out of everything that
//! needs a user session, sees an old version's behaviour and the tool PATH of an app that is gone.
//! Desktop replaces such a service instead of attaching, but only once its own app is gone:
//!
//! 1. Only a service Desktop launched is ever replaced. A service started on the command line or
//!    for unattended use (`desktop_child: false`) is never touched.
//! 2. Its app must be gone. A current service watches its app and says so (`parent_alive`); its
//!    only session holder is that app, so a gone app also means no session can come back. An
//!    older service (no `desktop_child` field) must be one Desktop recorded in `desktop-service`
//!    and must no longer be a child of a Tamma app (checked with `ps`; never on Windows).
//! 3. Never while a Desktop holding its session is connected (`desktop_sessions > 0`).
//! 4. It is asked to drain (`daemon.shutdown`); running work is interrupted and resumed by the
//!    next service's restart recovery. Only if it does not stop in time, and only while it still
//!    holds this home's lock and its pid is verifiably that service on this home (published pid,
//!    its state root and a `tammad` executable all agree), it is terminated.
//! 5. The new service is started only once the old one has released the state root lock.

use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

use crate::daemon_client::DaemonClient;

/// The build this app came from (`TAMMA_BUILD_ID` at compile time, as for `tammad`).
pub const APP_BUILD: Option<&str> = option_env!("TAMMA_BUILD_ID");
/// This app's version.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// How long an old service may drain after `daemon.shutdown` (its own drain is bounded at 15 s).
pub const RETIRE_DRAIN: Duration = Duration::from_secs(16);
/// The most one attach may spend replacing or waiting for an old service, end to end.
pub const ATTACH_BUDGET: Duration = Duration::from_secs(30);
/// How long a terminated service may take to exit before the next step.
#[cfg(unix)]
const TERMINATE_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
/// Executable names of the Tamma Desktop app (bundle and development builds).
const APP_EXECUTABLES: [&str; 2] = ["TammaDesktop", "tamma-desktop"];

/// Why Desktop replaces the service it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleService {
    /// Another version of Tamma launched it (e.g. before an update).
    OtherVersion,
    /// Same version number, another build.
    OtherBuild,
    /// Same build, but the app that launched it is gone.
    AppGone,
}

/// Decides whether the service described by `status` (`daemon.status`) must be replaced.
/// `verified`: this app's hello carried the service's user session. `recorded`:
/// `desktop-service` names this exact instance. `legacy_app_gone`: for an older service that
/// does not report `desktop_child`, its parent is no longer a Tamma app ([`legacy_app_gone`]).
pub fn stale_service(
    status: &Value,
    verified: bool,
    recorded: bool,
    legacy_app_gone: bool,
    app_version: &str,
    app_build: Option<&str>,
) -> Option<StaleService> {
    if verified {
        return None;
    }
    match status.get("desktop_child").and_then(Value::as_bool) {
        // Started on the command line or for unattended use.
        Some(false) => return None,
        // Its own watch says whether its app is still running (`null`: not watched).
        Some(true) if status["parent_alive"].as_bool() != Some(false) => return None,
        Some(true) => {}
        // An older service: only one Desktop recorded, and only once its app is gone.
        None if !(recorded && legacy_app_gone) => return None,
        None => {}
    }
    // A Desktop holding its session is connected: never pull it out from under it.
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
    Some(StaleService::AppGone)
}

/// Whether an older service's app is gone, from its parent as `ps` reports it: re-parented to
/// `init`/`launchd`, or to anything that is not a Tamma app (a subreaper). `parent_name` is the
/// parent's executable as `ps -o comm=` prints it.
pub fn launcher_gone(parent_pid: u32, parent_name: Option<&str>) -> bool {
    if parent_pid <= 1 {
        return true;
    }
    let Some(name) = parent_name.and_then(|n| Path::new(n.trim()).file_name()?.to_str()) else {
        return false;
    };
    let base = name.strip_suffix(".exe").unwrap_or(name);
    !APP_EXECUTABLES.contains(&base)
}

/// [`launcher_gone`] for the service whose `daemon.status` is `status`. `false` whenever it
/// cannot be told (and always on Windows): an older service is then kept, as before.
pub fn legacy_app_gone(status: &Value) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = status["pid"].as_u64().and_then(|p| u32::try_from(p).ok()) else {
            return false;
        };
        let Some(ppid) = ps_field(pid, "ppid=").and_then(|p| p.parse::<u32>().ok()) else {
            return false;
        };
        launcher_gone(ppid, ps_field(ppid, "comm=").as_deref())
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

/// Whether nothing holds the daemon's state root lock (`daemon.lock`) any more: released only
/// when the old process is gone. The probe holds the lock for an instant, so it is only used
/// while this app is about to start the service itself (under the link's connect lock), never
/// from a read-only status query; a `tammad` starting at that instant retries.
pub fn lock_released(root: &Path) -> bool {
    let Ok(file) = std::fs::File::open(root.join("daemon.lock")) else {
        return true;
    };
    #[cfg(unix)]
    {
        use rustix::fs::{flock, FlockOperation};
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
        // `LockFileEx`, as the daemon's own `File::try_lock`.
        #[allow(clippy::incompatible_msrv)]
        let locked = file.try_lock();
        match locked {
            Ok(()) => {
                #[allow(clippy::incompatible_msrv)]
                let _ = file.unlock();
                true
            }
            Err(_) => false,
        }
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

/// One `ps -o <field>` value for `pid`.
#[cfg(unix)]
fn ps_field(pid: u32, field: &str) -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", field])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !value.is_empty()).then_some(value)
}

#[cfg(unix)]
fn send_signal(pid: u32, signal: libc::c_int) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: `kill` takes plain integers; `pid` is a verified pid above 1 (never 0 or -1,
    // which would address process groups).
    unsafe {
        libc::kill(pid, signal);
    }
}

/// The pid of the service on `root` while it is still verifiably that service: it still holds
/// this home's lock (so it has not exited and handed its pid to another process) and every
/// account of it agrees ([`verified_service_pid`]).
#[cfg(unix)]
fn own_service_pid(root: &Path, status: &Value) -> Option<u32> {
    if lock_released(root) {
        return None;
    }
    let canonical = std::fs::canonicalize(root).ok()?;
    let published: Value =
        serde_json::from_slice(&std::fs::read(root.join("daemon.pid")).ok()?).ok()?;
    let pid = u32::try_from(status["pid"].as_u64()?).ok()?;
    verified_service_pid(&canonical, status, &published, &ps_field(pid, "comm=")?)
}

/// Asks the service behind `client` to drain and waits, until `deadline` at the latest, for the
/// state root to be free. If it does not stop within [`RETIRE_DRAIN`] it is terminated, on Unix
/// only and only while its pid is verifiably that service on this home (re-checked right before
/// each signal). Returns whether the state root is free for a new service.
pub async fn retire(
    root: &Path,
    client: &DaemonClient,
    status: &Value,
    deadline: tokio::time::Instant,
) -> bool {
    let drained_by = deadline.min(tokio::time::Instant::now() + RETIRE_DRAIN);
    let _ = tokio::time::timeout_at(drained_by, client.shutdown()).await;
    let _ = tokio::time::timeout_at(drained_by, client.closed()).await;
    if wait_lock_released(root, drained_by).await {
        return true;
    }
    #[cfg(unix)]
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        let Some(pid) = own_service_pid(root, status) else {
            break;
        };
        eprintln!("Tamma: the previous background service did not stop; ending it");
        send_signal(pid, signal);
        let by = deadline.min(tokio::time::Instant::now() + TERMINATE_WAIT);
        if wait_lock_released(root, by).await {
            return true;
        }
    }
    #[cfg(not(unix))]
    let _ = status;
    lock_released(root)
}

/// The background service as Settings shows it, from the live connection only (a leftover
/// `daemon.pid` after a crash proves nothing). Never carries a path, pid or account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceInfo {
    /// This app is connected to a service that answers.
    pub connected: bool,
    /// This app holds its user session (signed-in work and settings are available).
    pub session_live: bool,
    /// Tamma Desktop launched it (false: the command line); `None` when unknown.
    pub launched_by_app: Option<bool>,
    pub version: Option<String>,
    pub app_version: String,
    /// Same version and (when both are known) same build as this app.
    pub matches_app: Option<bool>,
    pub uptime_ms: Option<u64>,
}

impl ServiceInfo {
    /// `status` is the connected service's `daemon.status`, `None` when nothing answers.
    pub fn from_status(status: Option<&Value>, session_live: bool) -> Self {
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
            connected: status.is_some(),
            session_live: status.is_some() && session_live,
            launched_by_app: status.and_then(|s| s["desktop_child"].as_bool()),
            version,
            app_version: APP_VERSION.to_owned(),
            matches_app,
            uptime_ms: status.and_then(|s| s["uptime_ms"].as_u64()),
        }
    }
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

    /// A current service whose app is gone.
    fn orphan(extra: Value) -> Value {
        let mut s =
            status(json!({"desktop_child": true, "parent_alive": false, "desktop_sessions": 0}));
        for (k, v) in extra.as_object().unwrap() {
            s[k] = v.clone();
        }
        s
    }

    fn verdict(
        s: &Value,
        recorded: bool,
        legacy_gone: bool,
        build: Option<&str>,
    ) -> Option<StaleService> {
        stale_service(s, false, recorded, legacy_gone, "0.1.24", build)
    }

    #[test]
    fn keeps_a_service_this_app_holds_the_session_of() {
        let s = orphan(json!({"version": "0.1.21"}));
        assert_eq!(stale_service(&s, true, true, true, "0.1.24", None), None);
    }

    #[test]
    fn never_replaces_a_command_line_service() {
        // Reports itself as not Desktop's, even with a stale marker naming it.
        let s = status(json!({"version": "0.1.21", "desktop_child": false, "desktop_sessions": 0}));
        assert_eq!(verdict(&s, true, true, None), None);
        // An older service Desktop never recorded.
        let s = status(json!({"version": "0.1.21"}));
        assert_eq!(verdict(&s, false, true, None), None);
    }

    #[test]
    fn never_replaces_a_service_whose_app_still_runs() {
        // A current service: its app (another version, or another copy) is alive.
        let s = orphan(json!({"version": "0.1.23", "parent_alive": true}));
        assert_eq!(verdict(&s, true, true, None), None);
        // Not watched (embedded): unknown, so kept.
        let s = orphan(json!({"parent_alive": null}));
        assert_eq!(verdict(&s, false, false, None), None);
        // An older service whose app is still its parent (e.g. a v0.1.21 app still open).
        let s = status(json!({"version": "0.1.21"}));
        assert_eq!(verdict(&s, true, false, None), None);
    }

    #[test]
    fn replaces_a_desktop_service_left_without_its_app() {
        // The v0.1.21 case: no `desktop_child` field, recorded by Desktop, re-parented to launchd.
        let s = status(json!({"version": "0.1.21"}));
        assert_eq!(
            verdict(&s, true, true, None),
            Some(StaleService::OtherVersion)
        );
        // A current one whose app is gone (it is already draining itself).
        assert_eq!(
            verdict(&orphan(json!({})), false, false, None),
            Some(StaleService::AppGone)
        );
    }

    #[test]
    fn compares_builds_only_when_both_are_known() {
        let s = orphan(json!({"build": "aaa"}));
        assert_eq!(
            verdict(&s, false, false, Some("bbb")),
            Some(StaleService::OtherBuild)
        );
        assert_eq!(
            verdict(&s, false, false, Some("aaa")),
            Some(StaleService::AppGone)
        );
        let s = orphan(json!({"build": null}));
        assert_eq!(
            verdict(&s, false, false, Some("bbb")),
            Some(StaleService::AppGone)
        );
    }

    #[test]
    fn never_takes_a_service_a_desktop_is_using() {
        let s = orphan(json!({"version": "0.1.23", "desktop_sessions": 1}));
        assert_eq!(verdict(&s, true, true, None), None);
    }

    #[test]
    fn an_older_service_is_orphaned_only_once_no_tamma_app_is_its_parent() {
        assert!(launcher_gone(1, Some("/sbin/launchd")));
        assert!(launcher_gone(0, None));
        // Re-parented to a subreaper.
        assert!(launcher_gone(812, Some("/usr/lib/systemd/systemd")));
        // Still a child of a Tamma app (bundle or development build).
        assert!(!launcher_gone(
            812,
            Some("/Applications/TammaDesktop.app/Contents/MacOS/TammaDesktop")
        ));
        assert!(!launcher_gone(812, Some("tamma-desktop")));
        assert!(!launcher_gone(812, Some("TammaDesktop.exe")));
        // Cannot tell: kept.
        assert!(!launcher_gone(812, None));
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
        // Nothing to terminate while the published record names no verifiable service.
        assert_eq!(own_service_pid(dir.path(), &status(json!({}))), None);
        drop(held);
        assert!(lock_released(dir.path()));
    }

    #[test]
    fn settings_info_carries_no_path_and_flags_a_mismatch() {
        let s = status(json!({"version": "0.1.21", "desktop_child": true, "uptime_ms": 7_200_000}));
        let info = ServiceInfo::from_status(Some(&s), false);
        assert!(info.connected && !info.session_live);
        assert_eq!(info.matches_app, Some(APP_VERSION == "0.1.21"));
        assert_eq!(info.launched_by_app, Some(true));
        assert_eq!(info.uptime_ms, Some(7_200_000));
        let wire = serde_json::to_string(&info).unwrap();
        assert!(!wire.contains("/home/dev"), "{wire}");
        assert!(!wire.contains("4242"), "{wire}");

        let none = ServiceInfo::from_status(None, true);
        assert!(!none.connected && !none.session_live);
        assert_eq!(none.version, None);
        assert_eq!(none.matches_app, None);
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

    /// Against a real service: what it reports keeps a service a Desktop uses and one started on
    /// the command line, and retiring one drains it and releases its lock.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_services_report_enough_to_decide_and_retire_cleanly() {
        // Launched by Desktop, and that Desktop is still connected: kept.
        let (home, daemon) = real_service(true).await;
        let _holder = dial(home.path(), Some(daemon.user_session_secret())).await;
        let client = dial(home.path(), None).await;
        let status = client.status().await.unwrap();
        assert_eq!(status["desktop_child"], true);
        assert_eq!(status["desktop_sessions"], 1);
        let forced = {
            let mut s = status.clone();
            s["parent_alive"] = json!(false);
            s
        };
        assert_eq!(
            stale_service(&forced, false, false, false, APP_VERSION, APP_BUILD),
            None
        );
        daemon.shutdown().await;

        // Started on the command line: never replaced, even with no session at all.
        let (home, daemon) = real_service(false).await;
        let client = dial(home.path(), None).await;
        let status = client.status().await.unwrap();
        assert_eq!(status["desktop_child"], false);
        assert_eq!(
            stale_service(&status, false, true, true, APP_VERSION, APP_BUILD),
            None
        );
        daemon.shutdown().await;

        // Retiring drains it and frees the lock for a new one.
        let (home, daemon) = real_service(true).await;
        let client = dial(home.path(), None).await;
        assert!(!client.ack().unwrap().user_session_verified);
        let status = client.status().await.unwrap();
        assert!(!lock_released(home.path()));
        let deadline = tokio::time::Instant::now() + ATTACH_BUDGET;
        assert!(retire(home.path(), &client, &status, deadline).await);
        assert!(lock_released(home.path()));
        assert!(!home.path().join("daemon.pid").exists());
        daemon.wait().await;
    }
}
