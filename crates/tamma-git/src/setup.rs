//! Per-project worktree setup: one shell command, run once in every new managed worktree.
//!
//! The command comes from the project's config through a resolver the daemon installs
//! ([`Workspace::set_setup_hooks`]). It runs in the background with a clean environment:
//! a short allowlist, the names the project lists in `setup_env`, and the `TAMMA_*` variables.
//! Output goes to a local log file under the registry root, never into events.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::registry::WorktreeRecord;
use crate::Workspace;

/// How long a setup command may run before it is stopped and marked failed.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(600);

/// Inherited variables a setup command may see. Everything else is dropped.
const BASE_ENV: &[&str] = &["PATH", "HOME", "USER", "LANG", "TERM", "SHELL", "TMPDIR"];
#[cfg(windows)]
const PLATFORM_ENV: &[&str] = &[
    "SystemRoot",
    "ComSpec",
    "PATHEXT",
    "USERPROFILE",
    "TEMP",
    "TMP",
    "APPDATA",
    "LOCALAPPDATA",
];
#[cfg(not(windows))]
const PLATFORM_ENV: &[&str] = &[];

/// The outcome recorded on the worktree (mirrors T3 Code's setup script result).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SetupStatus {
    /// The command was launched. It stays `started` when it exits cleanly.
    Started,
    /// The project has no setup command.
    NoScript,
    /// A setup command exists but was not run (for example, the project config is invalid).
    Skipped,
    /// The command could not start, exited non-zero or timed out. The worktree is kept.
    Failed,
}

/// What the resolver decided for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupPlan {
    NoScript,
    Skip,
    Run {
        /// One shell command string.
        command: String,
        /// Names passed through from the daemon's environment. Values are never logged.
        env: Vec<String>,
    },
}

/// Maps the project root a worktree was created from to its setup plan.
pub type SetupResolver = Arc<dyn Fn(&Path) -> SetupPlan + Send + Sync>;
/// Called on every status change. Carries the status only.
pub type SetupNotifier = Arc<dyn Fn(&WorktreeRecord, SetupStatus) + Send + Sync>;

pub(crate) struct SetupHooks {
    ws: Weak<Workspace>,
    resolve: SetupResolver,
    notify: SetupNotifier,
}

impl std::fmt::Debug for SetupHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SetupHooks")
    }
}

/// A stable block of 10 ports per worktree in `20000..40000`.
pub fn port_base(worktree_id: &str) -> u16 {
    let d = Sha256::digest(worktree_id.as_bytes());
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 2000;
    // n < 2000, so the block start is at most 39990.
    20_000 + (n as u16) * 10
}

impl Workspace {
    /// Installs the setup resolver and status notifier. Without them no setup runs.
    pub fn set_setup_hooks(self: &Arc<Self>, resolve: SetupResolver, notify: SetupNotifier) {
        let _ = self.setup.set(SetupHooks {
            ws: Arc::downgrade(self),
            resolve,
            notify,
        });
    }

    /// A worktree's own scratch folder: the agent's `TMPDIR` (and `TMP`/`TEMP` on Windows)
    /// while it works there. It sits in Tamma's worktree data, outside the checkout so git
    /// never sees it, is made private (0700) on first use, and is removed with the worktree.
    pub fn scratch_dir(&self, worktree_id: &str) -> Result<PathBuf> {
        if !plain_worktree_id(worktree_id) {
            return Err(crate::GitError::InvalidId(worktree_id.to_owned()));
        }
        let canon_root = ensure_real_root(&self.layout.root)?;
        let canon_parent = ensure_real_child_dir(&canon_root, "scratch", false)?;
        ensure_real_child_dir(&canon_parent, worktree_id, true)
    }

    /// Removes a worktree's scratch folder, if it has one. Refuses to follow symlinks at any
    /// ancestor (`root`, `scratch`, or `scratch/<worktree_id>`).
    pub fn remove_scratch(&self, worktree_id: &str) {
        if !plain_worktree_id(worktree_id) {
            return;
        }
        let Some(canon_root) = existing_real_root(&self.layout.root) else {
            return;
        };
        let Some(canon_parent) = existing_real_child_dir(&canon_root, "scratch") else {
            return;
        };
        let Some(dir) = existing_real_child_dir(&canon_parent, worktree_id) else {
            return;
        };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The local setup log of a worktree.
    pub fn setup_log_path(&self, worktree_id: &str) -> PathBuf {
        self.layout
            .root
            .join("setup-logs")
            .join(format!("{worktree_id}.log"))
    }

    /// Resolves and starts the setup for a freshly created worktree. Never fails the create
    /// once the checkout exists: any problem becomes [`SetupStatus::Failed`] on the record.
    pub(crate) fn start_setup(
        &self,
        rec: WorktreeRecord,
        project_root: &Path,
    ) -> Result<WorktreeRecord> {
        let Some(hooks) = self.setup.get() else {
            return Ok(rec);
        };
        let id = rec.worktree_id.clone();
        let log = self.setup_log_path(&id);
        let status = match (hooks.resolve)(project_root) {
            SetupPlan::NoScript => SetupStatus::NoScript,
            SetupPlan::Skip => SetupStatus::Skipped,
            SetupPlan::Run { command, env } => {
                match self.spawn_setup(&rec, project_root, &command, &env) {
                    Ok(child) => {
                        self.running_setups().insert(id.clone(), child);
                        SetupStatus::Started
                    }
                    Err(e) => {
                        let _ = append_log(
                            &log,
                            &format!("[tamma] setup could not start: {e}\n"),
                            true,
                        );
                        SetupStatus::Failed
                    }
                }
            }
        };
        self.report_setup(&id, status, hooks);
        if status == SetupStatus::Started {
            let ws = hooks.ws.clone();
            let watcher_id = id.clone();
            let spawned = std::thread::Builder::new()
                .name("tamma-worktree-setup".into())
                .spawn(move || watch(ws, watcher_id));
            if let Err(e) = spawned {
                // Nobody would enforce the timeout: stop the setup now.
                if let Some(mut child) = self.running_setups().remove(&id) {
                    kill_tree(&mut child);
                }
                let _ = append_log(
                    &log,
                    &format!("\n[tamma] setup stopped: no watcher ({e})\n"),
                    false,
                );
                self.report_setup(&id, SetupStatus::Failed, hooks);
            }
        }
        // The checkout exists; a registry hiccup here must not fail the create.
        Ok(self.get(&id).unwrap_or(rec))
    }

    /// Records a status and notifies, only while the worktree still exists.
    fn report_setup(&self, worktree_id: &str, status: SetupStatus, hooks: &SetupHooks) {
        if self.set_setup_status(worktree_id, status).is_ok() {
            if let Ok(rec) = self.get(worktree_id) {
                (hooks.notify)(&rec, status);
            }
        }
    }

    fn running_setups(&self) -> std::sync::MutexGuard<'_, HashMap<String, Child>> {
        self.running_setups
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// Stops a still-running setup (called before its worktree is removed).
    pub(crate) fn stop_setup(&self, worktree_id: &str) {
        let child = self.running_setups().remove(worktree_id);
        if let Some(mut child) = child {
            kill_tree(&mut child);
        }
    }

    fn set_setup_status(&self, worktree_id: &str, status: SetupStatus) -> Result<()> {
        self.mutate(|m| {
            if let Some(rec) = m.worktree_mut(worktree_id) {
                rec.setup = Some(status);
                rec.updated_at = tamma_core::now_rfc3339();
            }
            Ok(())
        })
    }

    fn spawn_setup(
        &self,
        rec: &WorktreeRecord,
        project_root: &Path,
        command: &str,
        pass: &[String],
    ) -> std::io::Result<Child> {
        let log_path = self.setup_log_path(&rec.worktree_id);
        if let Some(dir) = log_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let log = std::fs::File::create(&log_path)?;
        let mut cmd = shell(command);
        cmd.current_dir(&rec.worktree_path)
            .env_clear()
            .envs(setup_env(pass, tamma_core::tool_path::var_os))
            .env("TAMMA_PROJECT_ROOT", project_root)
            .env("TAMMA_WORKTREE_PATH", &rec.worktree_path)
            .env("TAMMA_PORT_BASE", port_base(&rec.worktree_id).to_string())
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        cmd.spawn()
    }
}

/// The inherited part of the setup environment: the allowlist plus the project's names.
/// `TAMMA_*` names are never passed through; Tamma sets its own.
pub(crate) fn setup_env(
    pass: &[String],
    get: impl Fn(&str) -> Option<OsString>,
) -> Vec<(String, OsString)> {
    BASE_ENV
        .iter()
        .chain(PLATFORM_ENV)
        .map(|k| (*k).to_owned())
        .chain(
            pass.iter()
                .filter(|k| !k.to_ascii_uppercase().starts_with("TAMMA_"))
                .cloned(),
        )
        .filter_map(|k| get(&k).map(|v| (k, v)))
        .collect()
}

#[cfg(unix)]
fn shell(command: &str) -> Command {
    use std::os::unix::process::CommandExt as _;
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command).process_group(0);
    cmd
}

#[cfg(windows)]
fn shell(command: &str) -> Command {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new("cmd");
    cmd.arg("/D")
        .arg("/S")
        .arg("/C")
        .raw_arg(format!("\"{command}\""))
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

enum Outcome {
    Exited(std::process::ExitStatus),
    TimedOut,
    WaitFailed,
}

impl Outcome {
    fn ok(&self) -> bool {
        matches!(self, Outcome::Exited(s) if s.success())
    }
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::Exited(s) => write!(f, "exited: {s}"),
            Outcome::TimedOut => write!(f, "timed out after {}s", SETUP_TIMEOUT.as_secs()),
            Outcome::WaitFailed => f.write_str("could not be waited on"),
        }
    }
}

/// Polls the running setup until it exits or times out. A setup removed from the running set
/// (its worktree was removed) ends the watch silently.
fn watch(ws: Weak<Workspace>, id: String) {
    let deadline = Instant::now() + SETUP_TIMEOUT;
    let (ws, outcome) = loop {
        let Some(ws) = ws.upgrade() else { return };
        let step = {
            let mut running = ws.running_setups();
            let Some(child) = running.get_mut(&id) else {
                return;
            };
            let step = match child.try_wait() {
                Ok(Some(status)) => Some((Outcome::Exited(status), false)),
                Ok(None) if Instant::now() >= deadline => Some((Outcome::TimedOut, true)),
                Ok(None) => None,
                Err(_) => Some((Outcome::WaitFailed, true)),
            };
            step.map(|(outcome, kill)| (outcome, kill, running.remove(&id)))
        };
        match step {
            Some((outcome, kill, child)) => {
                if let (true, Some(mut child)) = (kill, child) {
                    kill_tree(&mut child);
                }
                break (ws, outcome);
            }
            None => {
                drop(ws);
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    };
    // `create = false`: a log removed with its worktree is not recreated.
    let _ = append_log(
        &ws.setup_log_path(&id),
        &format!("\n[tamma] setup {outcome}\n"),
        false,
    );
    if !outcome.ok() {
        if let Some(hooks) = ws.setup.get() {
            ws.report_setup(&id, SetupStatus::Failed, hooks);
        }
    }
}

fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{killpg, Signal};
        use nix::unistd::Pid;
        if let Ok(pgid) = i32::try_from(child.id()) {
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn plain_worktree_id(worktree_id: &str) -> bool {
    !worktree_id.is_empty()
        && worktree_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn ensure_real_root(root: &Path) -> Result<PathBuf> {
    match std::fs::symlink_metadata(root) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return Err(crate::GitError::UnsafePath(root.display().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir_all(root)?,
        Err(e) => return Err(e.into()),
    }
    Ok(tamma_core::paths::canonicalize(root)?)
}

fn existing_real_root(root: &Path) -> Option<PathBuf> {
    let meta = std::fs::symlink_metadata(root).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    tamma_core::paths::canonicalize(root).ok()
}

fn ensure_real_child_dir(parent_canon: &Path, child: &str, mode_700: bool) -> Result<PathBuf> {
    let dir = parent_canon.join(child);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return Err(crate::GitError::UnsafePath(dir.display().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            if mode_700 {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&dir)?;
        }
        Err(e) => return Err(e.into()),
    }
    #[cfg(unix)]
    if mode_700 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let final_meta = std::fs::symlink_metadata(&dir)?;
        if !final_meta.file_type().is_dir() || (final_meta.permissions().mode() & 0o777) != 0o700 {
            return Err(crate::GitError::UnsafePath(dir.display().to_string()));
        }
    }
    #[cfg(not(unix))]
    let _ = mode_700;
    let canon = tamma_core::paths::canonicalize(&dir)?;
    if canon != dir {
        return Err(crate::GitError::UnsafePath(dir.display().to_string()));
    }
    Ok(canon)
}

fn existing_real_child_dir(parent_canon: &Path, child: &str) -> Option<PathBuf> {
    let dir = parent_canon.join(child);
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    let canon = tamma_core::paths::canonicalize(&dir).ok()?;
    (canon == dir).then_some(canon)
}

fn append_log(path: &Path, text: &str, create: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    if create {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
    }
    std::fs::OpenOptions::new()
        .create(create)
        .append(true)
        .open(path)?
        .write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_base_is_stable_aligned_and_in_range() {
        let a = port_base("0190a1b2-0000-7000-8000-000000000001");
        assert_eq!(a, port_base("0190a1b2-0000-7000-8000-000000000001"));
        assert_ne!(a, port_base("0190a1b2-0000-7000-8000-000000000002"));
        for i in 0..500 {
            let p = port_base(&format!("wt-{i}"));
            assert!((20_000..=39_990).contains(&p));
            assert_eq!(p % 10, 0);
        }
    }

    #[test]
    fn env_is_allowlisted_and_never_passes_tamma_names() {
        let get = |k: &str| match k {
            "PATH" => Some("/usr/bin".into()),
            "FAKE_SECRET_FOR_TEST" => Some("nope".into()),
            "NPM_REGISTRY_FOR_TEST" => Some("yes".into()),
            "TAMMA_USER_SESSION_SECRET" => Some("nope".into()),
            _ => None,
        };
        let env = setup_env(
            &[
                "NPM_REGISTRY_FOR_TEST".into(),
                "TAMMA_USER_SESSION_SECRET".into(),
            ],
            get,
        );
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["PATH", "NPM_REGISTRY_FOR_TEST"]);
    }

    #[cfg(unix)]
    #[test]
    fn scratch_dir_and_remove_scratch_refuse_symlinked_ancestors_and_enforce_0700() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let ws_root = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&ws_root).unwrap();
        std::fs::create_dir_all(outside.join("wt-1")).unwrap();
        std::fs::write(outside.join("wt-1/keep.txt"), "important").unwrap();

        let ws = Workspace::open(crate::WorkspaceConfig::new(ws_root.clone())).unwrap();

        // Pre-existing scratch parent as a symlink to `outside`: both creation and deletion must
        // fail closed without touching `outside/wt-1`.
        std::os::unix::fs::symlink(&outside, ws_root.join("scratch")).unwrap();
        assert!(ws.scratch_dir("wt-1").is_err());
        ws.remove_scratch("wt-1");
        assert!(
            outside.join("wt-1/keep.txt").is_file(),
            "remove_scratch must never delete through a symlinked scratch parent"
        );
        std::fs::remove_file(ws_root.join("scratch")).unwrap();

        // Real scratch dir gets 0700 on create and restores 0700 on reuse.
        let dir = ws.scratch_dir("wt-1").unwrap();
        let mode = std::fs::symlink_metadata(&dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let reused = ws.scratch_dir("wt-1").unwrap();
        assert_eq!(reused, dir);
        let mode = std::fs::symlink_metadata(&dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);

        // Removing a real scratch dir works.
        ws.remove_scratch("wt-1");
        assert!(!dir.exists());
    }
}
