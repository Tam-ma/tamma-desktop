//! The daemon's tool `PATH` ([`tamma_core::tool_path`]): built once at start, read again when
//! Settings asks, when a tool appears in (or leaves) one of the install folders, and on
//! Windows when the environment changes (`WM_SETTINGCHANGE`, [`crate::win_env`]).
//!
//! Started from the Dock or Finder, macOS gives Tamma launchd's bare `PATH`; this is what lets
//! it find `claude` in `~/.local/bin` or `node` from nvm, and what the processes it starts get.
//! On Windows the `PATH` Tamma inherits is Explorer's from sign-in; the live one is read from
//! the registry instead. Each tool's result is logged when it changes: its path, or "not found"
//! with every folder looked in. Nothing else from the environment is logged.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::tool_path::{self, Refreshed, Resolver, ToolPathCache};

/// How long the install folders must be quiet after a change before the tools are looked up
/// again (an installer writes several files).
pub const WATCH_DEBOUNCE: Duration = Duration::from_secs(1);

/// How often the watcher looks for an install folder created since (nothing reports that).
const RESCAN: Duration = Duration::from_secs(60);

/// Builds the tool `PATH` for this process and makes it the one every process Tamma starts
/// gets. Called once from `main`, before any other thread starts (it sets this process's own
/// `PATH`, for programs started without Tamma's environment). `None` on Linux.
pub fn init(state_root: &Path) -> Option<&'static ToolPathCache> {
    // On every system, with or without a tool `PATH` cache: no tool comes from Tamma's folder.
    tool_path::set_excluded_roots(vec![state_root.to_path_buf()]);
    // Short (8.3) names are expanded before a folder is checked.
    #[cfg(windows)]
    tool_path::install_long_path_expander(crate::win_short_path::long_path);
    #[cfg(windows)]
    let registry: Option<std::sync::Arc<dyn tamma_core::tool_path::EnvRegistry>> =
        Some(std::sync::Arc::new(tamma_core::tool_path::SystemRegistry));
    // Read-only, to tell a desktop app installed without its command-line tool.
    #[cfg(windows)]
    tool_path::install_app_registry(std::sync::Arc::new(crate::win_env::SystemApps));
    #[cfg(not(windows))]
    let registry = None;
    let resolver = Resolver::from_process(&[state_root.to_path_buf()], registry)?;
    let cache = ToolPathCache::new(resolver);
    let first = cache.refresh(Duration::ZERO);
    if let Some(joined) = first.path.joined() {
        std::env::set_var("PATH", joined);
    }
    Some(tool_path::install(cache))
}

/// The variables a tool lookup uses: the latest `PATH`, the home and app-data folders, the
/// npm prefix and the version managers' folders.
fn lookup_env() -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "NPM_CONFIG_PREFIX",
        "PATHEXT",
        "FNM_DIR",
        "NVM_HOME",
        "NVM_SYMLINK",
        "XDG_DATA_HOME",
        "ASDF_DATA_DIR",
        "MISE_DATA_DIR",
    ]
    .into_iter()
    .filter_map(|k| Some((k.to_owned(), std::env::var(k).ok()?)))
    .collect();
    if let Some(path) = tool_path::var_os("PATH").and_then(|p| p.into_string().ok()) {
        vars.push(("PATH".to_owned(), path));
    }
    vars
}

/// Logs how the `PATH` was built (where the person's own `PATH` came from, the outcome, and
/// the entries: nothing else) and each tool's result. Called after logging starts, and again
/// whenever the `PATH` changes.
pub fn log_state(refreshed: Option<&Refreshed>) {
    if let Some(r) = refreshed {
        let entries: Vec<String> = r
            .path
            .entries
            .iter()
            .map(|e| e.display().to_string())
            .collect();
        let source = tool_path::global().map_or("none", |c| c.resolver().source());
        tracing::info!(
            source,
            login_shell = r.path.login_shell.outcome(),
            path = %entries.join(if cfg!(windows) { ";" } else { ":" }),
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
        // On Linux: the PATH Tamma started with; tools are still looked up again.
        log_state(None);
        return json!({ "refreshed": false, "changed": false });
    };
    log_refresh(&r);
    json!({
        "refreshed": r.fresh,
        "changed": r.changed,
        "login_shell": r.path.login_shell.outcome(),
    })
}

/// A running watcher ([`watch`]).
#[derive(Debug)]
pub struct Watching {
    pub thread: std::thread::JoinHandle<()>,
    /// Reports a change the folders can't show (the environment changed): the `PATH` is read
    /// again after the same quiet time.
    pub nudge: Sender<()>,
}

/// Watches the install folders that exist ([`ToolPathCache::watched_dirs`]), not recursively.
/// After a change (or a [`Watching::nudge`]) and [`WATCH_DEBOUNCE`] of quiet, reads the `PATH`
/// again, calls `on_change`, and watches the folders that exist then. Runs for the life of the
/// process.
pub fn watch(
    cache: &'static ToolPathCache,
    debounce: Duration,
    on_change: impl Fn(&Refreshed) + Send + 'static,
) -> std::io::Result<Watching> {
    watch_with::<notify::RecommendedWatcher>(cache, debounce, notify::Config::default(), on_change)
}

fn watch_with<W: notify::Watcher + Send + 'static>(
    cache: &'static ToolPathCache,
    debounce: Duration,
    config: notify::Config,
    on_change: impl Fn(&Refreshed) + Send + 'static,
) -> std::io::Result<Watching> {
    use notify::RecursiveMode;
    let (send, recv) = std::sync::mpsc::channel::<()>();
    let nudge = send.clone();
    let mut watcher = W::new(
        move |res: notify::Result<notify::Event>| {
            if res.is_ok() {
                let _ = send.send(());
            }
        },
        config,
    )
    .map_err(std::io::Error::other)?;
    let mut watched: Vec<PathBuf> = Vec::new();
    let rewatch = move |watcher: &mut W, watched: &mut Vec<PathBuf>| {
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
    let thread = std::thread::Builder::new()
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
                let mut r = cache.refresh(Duration::ZERO);
                if !r.fresh {
                    // Read within the last second (the floor between two reads): once more,
                    // after it, so this change is never missed.
                    std::thread::sleep(Duration::from_millis(1100));
                    r = cache.refresh(Duration::ZERO);
                }
                rewatch(&mut watcher, &mut watched);
                on_change(&r);
            }
        })?;
    Ok(Watching { thread, nudge })
}

fn log_refresh(result: &Refreshed) {
    log_state(result.changed.then_some(result));
}

/// Starts the watcher for the installed cache, logging each change; on Windows, also hears
/// `WM_SETTINGCHANGE` for the environment (an installer changed `Path`). Nothing on Linux.
pub fn start_watching() {
    let Some(cache) = tool_path::global() else {
        return;
    };
    let watching = match watch(cache, WATCH_DEBOUNCE, log_refresh) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "could not watch the tool install folders");
            return;
        }
    };
    #[cfg(windows)]
    if let Err(e) = crate::win_env::listen_for_environment_changes(watching.nudge.clone()) {
        tracing::warn!(error = %e, "could not listen for environment changes");
    }
    // Runs for the life of the process.
    std::mem::forget(watching);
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
            registry: None,
            windows: None,
            manager_vars: vec![],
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
        let claude = local_bin.join("claude");
        let expected = claude.clone();
        // PollWatcher completes its initial directory scan before watch() returns. A file
        // published after that scan remains observable even if the worker is descheduled.
        let _watching = watch_with::<notify::PollWatcher>(
            cache,
            Duration::ZERO,
            notify::Config::default().with_poll_interval(Duration::from_millis(100)),
            move |change| {
                if change.fresh && lookup(cache).as_ref() == Some(&expected) {
                    let _ = seen.send(());
                }
            },
        )
        .unwrap();
        let staged = home.join("claude");
        std::fs::write(&staged, "#!/bin/sh\necho 2.1.0\n").unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(staged, &claude).unwrap();

        changes.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(lookup(cache), Some(claude));
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::sync::{mpsc, Arc};
    use tamma_core::tool_path::{EnvScope, MemoryRegistry, WindowsFolders};

    fn cache(root: &Path, registry: Arc<MemoryRegistry>) -> &'static ToolPathCache {
        Box::leak(Box::new(ToolPathCache::new(Resolver {
            inherited: Some(r"C:\Windows\System32".into()),
            home: None,
            shell: None,
            npm_prefix: None,
            excluded: vec![],
            shell_env: vec![],
            timeout: Duration::from_secs(3),
            registry: Some(registry),
            windows: Some(WindowsFolders {
                user_profile: Some(root.join("home")),
                ..WindowsFolders::default()
            }),
            manager_vars: vec![],
        })))
    }

    fn lookup(cache: &ToolPathCache, name: &str) -> Option<PathBuf> {
        // Only the cached PATH: no home folder for the standard folders to come from.
        let env = vec![("PATH".to_owned(), cache.current().expect("a resolved PATH"))];
        tamma_providers::detect::resolve_executable_in_env(name, &env, true)
    }

    /// An installer adds its folder to the user `Path` and broadcasts `WM_SETTINGCHANGE`: the
    /// tool is found without a restart (the registry here is in memory).
    #[test]
    fn windows_a_path_changed_by_an_installer_is_picked_up_on_setting_change() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let tools = root.join(r"Programs\Tool\bin");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join("agy.exe"), b"MZ").unwrap();
        let reg = Arc::new(MemoryRegistry::default());
        reg.set(EnvScope::System, "Path", r"%SystemRoot%\system32", true);
        let cache = cache(&root, reg.clone());
        cache.refresh(Duration::ZERO);
        assert_eq!(lookup(cache, "agy"), None);

        let (seen, changes) = mpsc::channel();
        let watching = watch(cache, Duration::from_millis(200), move |r| {
            let _ = seen.send(r.changed);
        })
        .unwrap();
        let hwnd = crate::win_env::listen_for_environment_changes(watching.nudge.clone()).unwrap();
        reg.set(EnvScope::User, "Path", &tools.display().to_string(), false);
        crate::win_env::send_setting_change(hwnd, "Environment");
        let changed = changes
            .recv_timeout(Duration::from_secs(15))
            .expect("the environment change was seen");
        assert!(changed);
        assert_eq!(lookup(cache, "agy"), Some(tools.join("agy.exe")));
    }

    /// Claude Code's native installer puts `claude.exe` in `%USERPROFILE%\.local\bin` without
    /// touching `PATH`: the folder watcher finds it.
    #[test]
    fn windows_a_tool_installed_after_start_is_found_without_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let local_bin = root.join(r"home\.local\bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let cache = cache(&root, Arc::default());
        cache.refresh(Duration::ZERO);
        assert!(cache.watched_dirs().contains(&local_bin));
        assert_eq!(lookup(cache, "claude"), None);
        let (seen, changes) = mpsc::channel();
        let executable = local_bin.join("claude.exe");
        let expected = executable.clone();
        let _watching = watch_with::<notify::PollWatcher>(
            cache,
            Duration::ZERO,
            notify::Config::default().with_poll_interval(Duration::from_millis(100)),
            move |change| {
                if change.fresh && lookup(cache, "claude").as_ref() == Some(&expected) {
                    let _ = seen.send(());
                }
            },
        )
        .unwrap();
        let staged = root.join("claude.exe");
        std::fs::write(&staged, b"MZ").unwrap();
        std::fs::rename(staged, &executable).unwrap();
        changes
            .recv_timeout(Duration::from_secs(15))
            .expect("the install folder change was seen");
        assert_eq!(lookup(cache, "claude"), Some(local_bin.join("claude.exe")));
    }
}

#[cfg(test)]
#[path = "tool_path/tests/diagnostics.rs"]
mod diagnostics;
