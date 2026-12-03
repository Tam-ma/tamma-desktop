//! The daemon's tool `PATH` ([`tamma_core::tool_path`]): built once at start, read again when
//! Settings asks, and when a tool appears in (or leaves) one of the install folders.
//!
//! Started from the Dock or Finder, macOS gives Tamma launchd's bare `PATH`; this is what lets
//! it find `claude` in `~/.local/bin` or `node` from nvm, and what the processes it starts get.
//! Each tool's result is logged when it changes: its path, or "not found" with every folder
//! looked in. Nothing else from the environment is logged.

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::tool_path::{self, Refreshed, Resolver, ToolPathCache};

/// How long the install folders must be quiet after a change before the tools are looked up
/// again (an installer writes several files).
pub const WATCH_DEBOUNCE: Duration = Duration::from_secs(1);

/// How often the watcher looks for an install folder created since (nothing reports that).
#[cfg(unix)]
const RESCAN: Duration = Duration::from_secs(60);

/// Builds the tool `PATH` for this process and makes it the one every process Tamma starts
/// gets. Called once from `main`, before any other thread starts (it sets this process's own
/// `PATH`, for programs started without Tamma's environment). `None` off macOS.
pub fn init(state_root: &Path) -> Option<&'static ToolPathCache> {
    let resolver = Resolver::from_process(&[state_root.to_path_buf()])?;
    let cache = ToolPathCache::new(resolver);
    let first = cache.refresh(Duration::ZERO);
    if let Some(joined) = first.path.joined() {
        std::env::set_var("PATH", joined);
    }
    Some(tool_path::install(cache))
}

/// The variables a tool lookup uses: the latest `PATH`, the home folder and the npm prefix.
fn lookup_env() -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = ["HOME", "USERPROFILE", "NPM_CONFIG_PREFIX", "PATHEXT"]
        .into_iter()
        .filter_map(|k| Some((k.to_owned(), std::env::var(k).ok()?)))
        .collect();
    if let Some(path) = tool_path::var_os("PATH").and_then(|p| p.into_string().ok()) {
        vars.push(("PATH".to_owned(), path));
    }
    vars
}

/// Logs how the `PATH` was built (the login shell's outcome and the entries) and each tool's
/// result. Called after logging starts, and again whenever the `PATH` changes.
pub fn log_state(refreshed: Option<&Refreshed>) {
    if let Some(r) = refreshed {
        let entries: Vec<String> = r
            .path
            .entries
            .iter()
            .map(|e| e.display().to_string())
            .collect();
        tracing::info!(
            login_shell = r.path.login_shell.outcome(),
            path = %entries.join(":"),
            "tool PATH resolved"
        );
    }
    tamma_providers::detect::log_tool_lookup(&lookup_env());
}

/// `provider.tools.refresh`: reads the tool `PATH` again (`force`: now, as "Check again" asks;
/// otherwise unless it was read in the last few seconds) and logs each tool whose result
/// changed.
pub fn refresh(force: bool) -> Value {
    let max_age = if force {
        Duration::ZERO
    } else {
        tool_path::CACHE_AGE
    };
    let Some(r) = tool_path::refresh(max_age) else {
        // Off macOS: the PATH Tamma started with; tools are still looked up again.
        log_state(None);
        return json!({ "refreshed": false, "changed": false });
    };
    log_state(r.changed.then_some(&r));
    json!({
        "refreshed": r.fresh,
        "changed": r.changed,
        "login_shell": r.path.login_shell.outcome(),
    })
}

/// Watches the install folders that exist ([`ToolPathCache::watched_dirs`]), not recursively.
/// After a change and [`WATCH_DEBOUNCE`] of quiet, reads the `PATH` again, calls `on_change`,
/// and watches the folders that exist then. Runs for the life of the process.
#[cfg(unix)]
pub fn watch(
    cache: &'static ToolPathCache,
    debounce: Duration,
    on_change: impl Fn(&Refreshed) + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    use notify::{RecursiveMode, Watcher};
    let (send, recv) = std::sync::mpsc::channel::<()>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            let _ = send.send(());
        }
    })
    .map_err(std::io::Error::other)?;
    let mut watched: Vec<PathBuf> = Vec::new();
    let rewatch = move |watcher: &mut notify::RecommendedWatcher, watched: &mut Vec<PathBuf>| {
        let now = cache.watched_dirs();
        for gone in watched.iter().filter(|d| !now.contains(d)) {
            let _ = watcher.unwatch(gone);
        }
        for dir in now.iter().filter(|d| !watched.contains(d)) {
            let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
        }
        *watched = now;
    };
    rewatch(&mut watcher, &mut watched);
    std::thread::Builder::new()
        .name("tool-path-watch".into())
        .spawn(move || {
            use std::sync::mpsc::RecvTimeoutError;
            loop {
                match recv.recv_timeout(RESCAN) {
                    Ok(()) => {
                        // Wait for the folders to be quiet.
                        while recv.recv_timeout(debounce).is_ok() {}
                    }
                    // A folder no event can report yet: one created for the first time.
                    Err(RecvTimeoutError::Timeout) if cache.watched_dirs() != watched => {}
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                let r = cache.refresh(Duration::ZERO);
                rewatch(&mut watcher, &mut watched);
                on_change(&r);
            }
        })
}

/// Starts the watcher for the installed cache, logging each change. Nothing off macOS.
pub fn start_watching() {
    #[cfg(unix)]
    if let Some(cache) = tool_path::global() {
        if let Err(e) = watch(cache, WATCH_DEBOUNCE, |r| log_state(r.changed.then_some(r))) {
            tracing::warn!(error = %e, "could not watch the tool install folders");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    #[test]
    fn a_tool_installed_after_start_is_found_without_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let cache: &'static ToolPathCache = Box::leak(Box::new(ToolPathCache::new(Resolver {
            inherited: Some("/usr/bin:/bin".into()),
            home: Some(home.clone()),
            shell: None,
            npm_prefix: None,
            excluded: vec![],
            shell_env: vec![],
            timeout: Duration::from_secs(3),
        })));
        cache.refresh(Duration::ZERO);
        let lookup = |cache: &ToolPathCache| {
            // Only the cached PATH: no home folder for the standard folders to come from.
            let env = vec![("PATH".to_owned(), cache.current().unwrap())];
            tamma_providers::detect::resolve_executable_in_env("claude", &env, false)
        };
        assert_eq!(lookup(cache), None);
        assert!(cache.watched_dirs().contains(&local_bin));

        let (seen, changes) = mpsc::channel();
        let _watch = watch(cache, Duration::from_millis(200), move |_| {
            let _ = seen.send(());
        })
        .unwrap();
        // Give the watcher a moment to start, then install.
        std::thread::sleep(Duration::from_millis(500));
        let claude = local_bin.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho 2.1.0\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        changes
            .recv_timeout(Duration::from_secs(15))
            .expect("the install folder change was seen");
        assert_eq!(lookup(cache), Some(claude));
    }
}
