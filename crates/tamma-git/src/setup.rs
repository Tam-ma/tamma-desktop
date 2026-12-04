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

use crate::deps::{
    self, DepsHooks, DepsInstallPlan, DepsMode, DepsOutcome, DepsRecheck, DepsRecord, Ecosystem,
    MatchEvaluation, NoMatchReason,
};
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

    /// Configures worktree dependency provisioning hooks (runtime probe, CoW/link backend, and
    /// automation dial lookup). Defaults to the real system implementations with deferred installs.
    pub fn set_deps_hooks(&self, hooks: DepsHooks) {
        *self.deps_hooks.lock().unwrap_or_else(|p| p.into_inner()) = hooks;
    }

    fn deps_hooks_snapshot(&self) -> DepsHooks {
        self.deps_hooks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn running_deps_installs(&self) -> std::sync::MutexGuard<'_, HashMap<String, Child>> {
        self.running_deps_installs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn notify_deps_done(&self) {
        let (_g, cv) = &*self.deps_done;
        cv.notify_all();
    }

    /// A worktree's own scratch folder: the agent's `TMPDIR` (and `TMP`/`TEMP` on Windows)
    /// while it works there. It sits in Tamma's worktree data, outside the checkout so git
    /// never sees it, is made private (0700) on first use, and is removed with the worktree.
    pub fn scratch_dir(&self, worktree_id: &str) -> Result<PathBuf> {
        if worktree_id.is_empty()
            || !worktree_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(crate::GitError::InvalidId(worktree_id.to_owned()));
        }
        let parent = self.layout.root.join("scratch");
        std::fs::create_dir_all(&parent)?;
        let dir = parent.join(worktree_id);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(crate::GitError::UnsafePath(dir.display().to_string())),
            Err(_) => {
                #[cfg_attr(not(unix), allow(unused_mut))]
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder.create(&dir)?;
            }
        }
        Ok(tamma_core::paths::canonicalize(&dir)?)
    }

    /// Removes a worktree's scratch folder, if it has one.
    pub(crate) fn remove_scratch(&self, worktree_id: &str) {
        let dir = self.layout.root.join("scratch").join(worktree_id);
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The local setup log of a worktree.
    pub fn setup_log_path(&self, worktree_id: &str) -> PathBuf {
        self.layout
            .root
            .join("setup-logs")
            .join(format!("{worktree_id}.log"))
    }

    /// Resolves and starts dependency provisioning and project setup for a freshly created
    /// worktree. Never fails the create once the checkout exists: any problem becomes a recorded
    /// status on the worktree.
    pub(crate) fn start_setup(
        &self,
        rec: WorktreeRecord,
        project_root: &Path,
    ) -> Result<WorktreeRecord> {
        let id = rec.worktree_id.clone();
        self.provision_deps(&rec, project_root);

        let Some(hooks) = self.setup.get() else {
            return Ok(self.get(&id).unwrap_or(rec));
        };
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

    fn provision_deps(&self, rec: &WorktreeRecord, project_root: &Path) {
        let hooks = self.deps_hooks_snapshot();
        let (runtime_probe, share_backend, dial_lookup) =
            (hooks.runtime_probe, hooks.share_backend, hooks.dial_lookup);
        let canonical_project = tamma_core::paths::canonicalize(project_root)
            .unwrap_or_else(|_| project_root.to_path_buf());
        let eval = deps::evaluate_match(
            &self.git,
            &canonical_project,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            runtime_probe.as_ref(),
        );
        match eval {
            MatchEvaluation::Matched(plan) => {
                let record =
                    match deps::execute_share(&plan, &rec.worktree_path, share_backend.as_ref()) {
                        Ok(r) => r,
                        Err(_) => {
                            let _ = append_log(
                                &self.setup_log_path(&rec.worktree_id),
                                "[tamma] dependency share failed\n",
                                true,
                            );
                            DepsRecord {
                                mode: DepsMode::None,
                                ecosystem: plan.ecosystem,
                                outcome: DepsOutcome::Failed,
                                action_id: Some(deps::DepsAction::Share.action_id().to_owned()),
                                action_level: Some(deps::DepsAction::Share.level()),
                                lockfile_rel: Some(plan.lockfile_rel),
                                lockfile_sha256: Some(plan.lockfile_sha256),
                                project_root: Some(canonical_project),
                                ..DepsRecord::default()
                            }
                        }
                    };
                let _ = self.set_deps_record(&rec.worktree_id, record);
            }
            MatchEvaluation::NoMatch {
                ecosystem,
                reason: NoMatchReason::NotNeeded,
                ..
            } => {
                let _ = self.set_deps_record(&rec.worktree_id, DepsRecord::not_needed(ecosystem));
            }
            MatchEvaluation::NoMatch { ecosystem, .. } => {
                let rt = runtime_probe.current_runtime(ecosystem);
                let target_os = rt.as_ref().map_or(std::env::consts::OS, |r| r.os.as_str());
                let target_arch = rt
                    .as_ref()
                    .map_or(std::env::consts::ARCH, |r| r.arch.as_str());
                let Some(plan) = deps::plan_install(
                    &self.git,
                    &rec.worktree_path,
                    Some(&rec.resolved_base_oid),
                    false,
                    target_os,
                    target_arch,
                ) else {
                    let _ =
                        self.set_deps_record(&rec.worktree_id, DepsRecord::not_needed(ecosystem));
                    return;
                };
                let record =
                    self.apply_install_plan(rec, &canonical_project, &plan, dial_lookup.as_deref());
                let _ = self.set_deps_record(&rec.worktree_id, record);
            }
        }
    }

    fn apply_install_plan(
        &self,
        rec: &WorktreeRecord,
        project_root: &Path,
        plan: &DepsInstallPlan,
        dial_lookup: Option<&(dyn Fn() -> u8 + Send + Sync)>,
    ) -> DepsRecord {
        let mut record = DepsRecord {
            mode: DepsMode::None,
            ecosystem: plan.ecosystem,
            outcome: DepsOutcome::Pending,
            action_id: Some(plan.action.action_id().to_owned()),
            action_level: Some(plan.action.level()),
            script_packages: plan.script_packages,
            project_config_escalation: plan.project_config_escalation,
            lockfile_rel: Some(plan.lockfile_rel.clone()),
            lockfile_sha256: Some(plan.lockfile_sha256.clone()),
            dep_entries: Vec::new(),
            project_root: Some(project_root.to_path_buf()),
            linked_targets: Vec::new(),
            pending_reason: Some("awaiting_approval".into()),
        };

        let auto_allowed = dial_lookup.is_some_and(|dial| dial() >= plan.action.level());
        if !auto_allowed {
            return record;
        }

        // Only spawn asynchronously when we have a Weak<Workspace> handle to watch and enforce timeout.
        let Some(hooks) = self.setup.get() else {
            return record;
        };
        match self.spawn_deps_install(rec, project_root, plan) {
            Ok(child) => {
                self.running_deps_installs()
                    .insert(rec.worktree_id.clone(), child);
                record.pending_reason = Some("installing".into());
                let ws = hooks.ws.clone();
                let id = rec.worktree_id.clone();
                let mode_after = plan.mode_after_install;
                let spawned = std::thread::Builder::new()
                    .name("tamma-worktree-deps".into())
                    .spawn(move || watch_deps_install(ws, id, mode_after));
                if spawned.is_err() {
                    if let Some(mut child) = self.running_deps_installs().remove(&rec.worktree_id) {
                        kill_tree(&mut child);
                    }
                    self.notify_deps_done();
                    record.outcome = DepsOutcome::Failed;
                    record.pending_reason = None;
                }
            }
            Err(_) => {
                let _ = append_log(
                    &self.setup_log_path(&rec.worktree_id),
                    "[tamma] dependency install could not start\n",
                    true,
                );
                record.outcome = DepsOutcome::Failed;
                record.pending_reason = None;
            }
        }
        record
    }

    /// Re-checks the worktree's lockfile hash at the start of a step. If the lockfile changed
    /// while dependencies are cloned or linked (or installed), drops the old link/clone and
    /// switches the worktree to the install path.
    pub fn recheck_deps(&self, worktree_id: &str) -> Result<DepsRecheck> {
        let rec = self.get(worktree_id)?;
        let prev = rec.deps.clone();
        let det = deps::detect_ecosystem(&rec.worktree_path);
        let current_sha = det
            .lockfile_rel
            .as_deref()
            .and_then(|rel| deps::sha256_file(&rec.worktree_path, rel));

        let prev_ecosystem = prev.as_ref().map_or(Ecosystem::None, |d| d.ecosystem);
        let prev_lock_rel = prev.as_ref().and_then(|d| d.lockfile_rel.as_deref());
        let prev_lock_sha = prev.as_ref().and_then(|d| d.lockfile_sha256.as_deref());
        let prev_mode = prev.as_ref().map_or(DepsMode::None, |d| d.mode);

        let unchanged = prev_ecosystem == det.ecosystem
            && prev_lock_rel == det.lockfile_rel.as_deref()
            && prev_lock_sha == current_sha.as_deref();
        if unchanged {
            return Ok(DepsRecheck::Unchanged(prev));
        }

        // Stop any in-flight install for the stale lockfile.
        if let Some(mut child) = self.running_deps_installs().remove(worktree_id) {
            kill_tree(&mut child);
            self.notify_deps_done();
        }

        // If deps were cloned or linked, drop the link/clone cleanly without touching the project checkout.
        if matches!(prev_mode, DepsMode::Cloned | DepsMode::Linked) {
            if let Some(d) = &prev {
                for rel in &d.dep_entries {
                    let _ = deps::remove_worktree_dep_entry(&rec.worktree_path, rel);
                }
            }
        }

        let hooks = self.deps_hooks_snapshot();
        let (runtime_probe, _share_backend, dial_lookup) =
            (hooks.runtime_probe, hooks.share_backend, hooks.dial_lookup);
        let project_root = prev
            .as_ref()
            .and_then(|d| d.project_root.clone())
            .unwrap_or_else(|| rec.worktree_path.clone());

        if !det.ecosystem.needs_worktree_deps() {
            let record = DepsRecord::not_needed(det.ecosystem);
            self.set_deps_record(worktree_id, record.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(DepsRecheck::Changed {
                dropped_previous: prev_mode,
                record,
                plan: None,
            });
        }

        let rt = runtime_probe.current_runtime(det.ecosystem);
        let target_os = rt.as_ref().map_or(std::env::consts::OS, |r| r.os.as_str());
        let target_arch = rt
            .as_ref()
            .map_or(std::env::consts::ARCH, |r| r.arch.as_str());
        let Some(plan) = deps::plan_install(
            &self.git,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            true,
            target_os,
            target_arch,
        ) else {
            let record = DepsRecord::not_needed(det.ecosystem);
            self.set_deps_record(worktree_id, record.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(DepsRecheck::Changed {
                dropped_previous: prev_mode,
                record,
                plan: None,
            });
        };

        let record = self.apply_install_plan(&rec, &project_root, &plan, dial_lookup.as_deref());
        self.set_deps_record(worktree_id, record.clone())?;
        self.emit_deps_event(worktree_id);
        Ok(DepsRecheck::Changed {
            dropped_previous: prev_mode,
            record,
            plan: Some(plan),
        })
    }

    /// Runs the planned dependency install synchronously (used once a pending install is approved).
    /// Resolves the package manager ONLY from trusted locations and runs with an allowlisted env.
    pub fn run_deps_install(&self, worktree_id: &str) -> Result<DepsRecord> {
        let rec = self.get(worktree_id)?;
        let runtime_probe = self.deps_hooks_snapshot().runtime_probe;
        let det = deps::detect_ecosystem(&rec.worktree_path);
        if !det.ecosystem.needs_worktree_deps() {
            let record = DepsRecord::not_needed(det.ecosystem);
            self.set_deps_record(worktree_id, record.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(record);
        }
        let rt = runtime_probe.current_runtime(det.ecosystem);
        let target_os = rt.as_ref().map_or(std::env::consts::OS, |r| r.os.as_str());
        let target_arch = rt
            .as_ref()
            .map_or(std::env::consts::ARCH, |r| r.arch.as_str());
        let project_root = rec
            .deps
            .as_ref()
            .and_then(|d| d.project_root.clone())
            .unwrap_or_else(|| rec.worktree_path.clone());
        let Some(plan) = deps::plan_install(
            &self.git,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            false,
            target_os,
            target_arch,
        ) else {
            let record = DepsRecord::not_needed(det.ecosystem);
            self.set_deps_record(worktree_id, record.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(record);
        };

        let mut record = DepsRecord {
            mode: DepsMode::None,
            ecosystem: plan.ecosystem,
            outcome: DepsOutcome::Failed,
            action_id: Some(plan.action.action_id().to_owned()),
            action_level: Some(plan.action.level()),
            script_packages: plan.script_packages,
            project_config_escalation: plan.project_config_escalation,
            lockfile_rel: Some(plan.lockfile_rel.clone()),
            lockfile_sha256: Some(plan.lockfile_sha256.clone()),
            dep_entries: Vec::new(),
            project_root: Some(project_root.clone()),
            linked_targets: Vec::new(),
            pending_reason: None,
        };

        match self.spawn_deps_install(&rec, &project_root, &plan) {
            Ok(mut child) => {
                let deadline = Instant::now() + SETUP_TIMEOUT;
                let ok = loop {
                    match child.try_wait() {
                        Ok(Some(status)) => break status.success(),
                        Ok(None) if Instant::now() >= deadline => {
                            kill_tree(&mut child);
                            break false;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                        Err(_) => {
                            kill_tree(&mut child);
                            break false;
                        }
                    }
                };
                if ok {
                    record.mode = plan.mode_after_install;
                    record.outcome = DepsOutcome::Ready;
                }
            }
            Err(_) => {
                let _ = append_log(
                    &self.setup_log_path(worktree_id),
                    "[tamma] dependency install could not start\n",
                    true,
                );
            }
        }
        self.set_deps_record(worktree_id, record.clone())?;
        self.emit_deps_event(worktree_id);
        self.notify_deps_done();
        Ok(record)
    }

    /// Marks a pending dependency install as skipped (e.g., declined by the user).
    pub fn mark_deps_skipped(&self, worktree_id: &str) -> Result<DepsRecord> {
        let rec = self.get(worktree_id)?;
        let mut deps = rec.deps.unwrap_or_default();
        deps.outcome = DepsOutcome::Skipped;
        deps.pending_reason = None;
        self.set_deps_record(worktree_id, deps.clone())?;
        self.emit_deps_event(worktree_id);
        self.notify_deps_done();
        Ok(deps)
    }

    /// Waits for an in-flight background dependency install on `worktree_id` up to `timeout`.
    pub fn wait_for_pending_deps_install(
        &self,
        worktree_id: &str,
        timeout: Duration,
    ) -> Result<DepsOutcome> {
        let deadline = Instant::now() + timeout;
        let (lock, cv) = &*self.deps_done;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        while self.running_deps_installs().contains_key(worktree_id) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (g, res) = cv
                .wait_timeout(guard, rem)
                .unwrap_or_else(|p| p.into_inner());
            guard = g;
            if res.timed_out() {
                break;
            }
        }
        drop(guard);
        let rec = self.get(worktree_id)?;
        Ok(rec.deps.map_or(DepsOutcome::None, |d| d.outcome))
    }

    fn emit_deps_event(&self, worktree_id: &str) {
        if let Some(hooks) = self.setup.get() {
            if let Ok(rec) = self.get(worktree_id) {
                let status = rec.setup.unwrap_or(SetupStatus::NoScript);
                (hooks.notify)(&rec, status);
            }
        }
    }

    fn set_deps_record(&self, worktree_id: &str, deps: DepsRecord) -> Result<()> {
        self.mutate(|m| {
            if let Some(rec) = m.worktree_mut(worktree_id) {
                rec.deps = Some(deps);
                rec.updated_at = tamma_core::now_rfc3339();
            }
            Ok(())
        })
    }

    fn spawn_deps_install(
        &self,
        rec: &WorktreeRecord,
        project_root: &Path,
        plan: &DepsInstallPlan,
    ) -> std::io::Result<Child> {
        let (program, args) = plan.argv.split_first().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty install argv")
        })?;
        let raw_path = tamma_core::tool_path::var_os("PATH")
            .and_then(|p| p.into_string().ok())
            .unwrap_or_default();
        let resolved =
            deps::resolve_trusted_binary(program, project_root, &rec.worktree_path, &raw_path)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
        let scratch = self.scratch_dir(&rec.worktree_id).ok();
        let env = deps::build_install_env(
            tamma_core::tool_path::var_os,
            project_root,
            &rec.worktree_path,
            scratch.as_deref(),
        );
        let log_path = self.setup_log_path(&rec.worktree_id);
        if let Some(dir) = log_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        let mut cmd = Command::new(&resolved);
        cmd.args(args)
            .current_dir(tamma_core::paths::simplified(&rec.worktree_path))
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.spawn()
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

    /// Stops a still-running setup or background dependency install (called before its worktree
    /// is removed).
    pub(crate) fn stop_setup(&self, worktree_id: &str) {
        let child = self.running_setups().remove(worktree_id);
        if let Some(mut child) = child {
            kill_tree(&mut child);
        }
        let deps_child = self.running_deps_installs().remove(worktree_id);
        if let Some(mut child) = deps_child {
            kill_tree(&mut child);
            self.notify_deps_done();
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

fn watch_deps_install(ws: Weak<Workspace>, id: String, mode_after_install: DepsMode) {
    let deadline = Instant::now() + SETUP_TIMEOUT;
    let (ws, outcome) = loop {
        let Some(ws) = ws.upgrade() else { return };
        let step = {
            let mut running = ws.running_deps_installs();
            let Some(child) = running.get_mut(&id) else {
                ws.notify_deps_done();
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
    let _ = append_log(
        &ws.setup_log_path(&id),
        &format!("\n[tamma] deps install {outcome}\n"),
        false,
    );
    if let Ok(rec) = ws.get(&id) {
        let mut deps = rec.deps.unwrap_or_default();
        if outcome.ok() {
            deps.mode = mode_after_install;
            deps.outcome = DepsOutcome::Ready;
        } else {
            deps.outcome = DepsOutcome::Failed;
        }
        deps.pending_reason = None;
        let _ = ws.set_deps_record(&id, deps);
        ws.emit_deps_event(&id);
    }
    ws.notify_deps_done();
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
}
