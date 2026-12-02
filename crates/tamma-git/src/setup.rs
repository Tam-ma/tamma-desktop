//! Per-project worktree setup: one shell command, run once in every new managed worktree.
//!
//! The command comes from the project's config through a resolver the daemon installs
//! ([`Workspace::set_setup_hooks`]). It runs in the background with a clean environment:
//! a short allowlist, the names the project lists in `setup_env`, and the `TAMMA_*` variables.
//! Output goes to a local log file under the registry root, never into events.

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

    /// The local setup log of a worktree.
    pub fn setup_log_path(&self, worktree_id: &str) -> PathBuf {
        self.layout
            .root
            .join("setup-logs")
            .join(format!("{worktree_id}.log"))
    }

    /// Resolves and starts the setup for a freshly created worktree. Never fails the create:
    /// any problem becomes [`SetupStatus::Failed`] on the record.
    pub(crate) fn start_setup(
        &self,
        rec: WorktreeRecord,
        project_root: &Path,
    ) -> Result<WorktreeRecord> {
        let Some(hooks) = self.setup.get() else {
            return Ok(rec);
        };
        let (status, child) = match (hooks.resolve)(project_root) {
            SetupPlan::NoScript => (SetupStatus::NoScript, None),
            SetupPlan::Skip => (SetupStatus::Skipped, None),
            SetupPlan::Run { command, env } => {
                match self.spawn_setup(&rec, project_root, &command, &env) {
                    Ok(child) => (SetupStatus::Started, Some(child)),
                    Err(e) => {
                        let _ = append_log(
                            &self.setup_log_path(&rec.worktree_id),
                            &format!("[tamma] setup could not start: {e}\n"),
                        );
                        (SetupStatus::Failed, None)
                    }
                }
            }
        };
        self.set_setup_status(&rec.worktree_id, status)?;
        let rec = self.get(&rec.worktree_id)?;
        (hooks.notify)(&rec, status);
        if let Some(child) = child {
            let ws = hooks.ws.clone();
            let notify = hooks.notify.clone();
            let id = rec.worktree_id.clone();
            let log = self.setup_log_path(&id);
            std::thread::Builder::new()
                .name("tamma-worktree-setup".into())
                .spawn(move || {
                    let outcome = wait(child, SETUP_TIMEOUT);
                    let _ = append_log(&log, &format!("\n[tamma] setup {outcome}\n"));
                    if outcome.ok() {
                        return;
                    }
                    let Some(ws) = ws.upgrade() else { return };
                    if ws.set_setup_status(&id, SetupStatus::Failed).is_ok() {
                        if let Ok(rec) = ws.get(&id) {
                            notify(&rec, SetupStatus::Failed);
                        }
                    }
                })?;
        }
        Ok(rec)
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
            .envs(setup_env(pass, |k| std::env::var_os(k)))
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

fn wait(mut child: Child, timeout: Duration) -> Outcome {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Outcome::Exited(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_tree(&mut child);
                return Outcome::TimedOut;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => {
                kill_tree(&mut child);
                return Outcome::WaitFailed;
            }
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

fn append_log(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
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
}
