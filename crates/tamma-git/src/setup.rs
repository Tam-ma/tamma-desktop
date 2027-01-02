//! Per-project worktree setup: one shell command, run once in every new managed worktree.
//!
//! The command comes from the project's config through a resolver the daemon installs
//! ([`Workspace::set_setup_hooks`]). It runs in the background with a clean environment:
//! a short allowlist, the names the project lists in `setup_env`, and the `TAMMA_*` variables.
//! Output goes to a local log file under the registry root, never into events.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::deps::{
    self, DepsHooks, DepsInstallPlan, DepsInstallRun, DepsMode, DepsOutcome, DepsRecheck,
    DepsRecord, Ecosystem, InstallHostsProvider, MatchEvaluation, NoMatchReason,
};
use crate::error::Result;
use crate::install_proxy::{
    collect_allowed_hosts, BlockedInstallHost, InstallProxy, InstallProxyConfig,
};
use crate::registry::WorktreeRecord;
use crate::Workspace;

/// A running background dependency install paired with its per-install proxy and Linux bwrap
/// mount-point lease. Terminating via [`Self::terminate_and_release`] guarantees the process tree
/// is killed and reaped BEFORE stopping/dropping the proxy and releasing the mount lease.
#[derive(Debug)]
pub(crate) struct RunningDepsInstall {
    pub(crate) gen_id: u64,
    pub(crate) child: Child,
    pub(crate) proxy: Option<InstallProxy>,
    _mount_lease: Option<tamma_sandbox::MountLease>,
}

impl RunningDepsInstall {
    fn terminate_and_release(mut self) -> (Vec<BlockedInstallHost>, bool) {
        kill_tree(&mut self.child);
        let result = if let Some(proxy) = self.proxy.take() {
            proxy.stop();
            let blocked = proxy.blocked_hosts();
            let upstream = proxy.suspected_upstream_proxy();
            drop(proxy);
            (blocked, upstream)
        } else {
            (Vec::new(), false)
        };
        // `_mount_lease` drops when `self` ends here, AFTER `kill_tree` has killed and reaped
        // `child` and `proxy` has stopped.
        result
    }
}

/// Result of spawning one dependency install process plus its per-install proxy and mount lease.
#[derive(Debug)]
struct SpawnedDepsInstall {
    child: Child,
    proxy: Option<InstallProxy>,
    mount_lease: Option<tamma_sandbox::MountLease>,
}

impl SpawnedDepsInstall {
    fn into_running(self, gen_id: u64) -> RunningDepsInstall {
        RunningDepsInstall {
            gen_id,
            child: self.child,
            proxy: self.proxy,
            _mount_lease: self.mount_lease,
        }
    }

    fn terminate_and_release(mut self) -> (Vec<BlockedInstallHost>, bool) {
        kill_tree(&mut self.child);
        let result = if let Some(proxy) = self.proxy.take() {
            proxy.stop();
            let blocked = proxy.blocked_hosts();
            let upstream = proxy.suspected_upstream_proxy();
            drop(proxy);
            (blocked, upstream)
        } else {
            (Vec::new(), false)
        };
        // `mount_lease` drops when `self` ends here, AFTER `kill_tree` has killed and reaped
        // `child` and `proxy` has stopped.
        result
    }
}

/// A reserved, pre-checked dependency install retry produced by
/// [`Workspace::prepare_deps_retry`].
///
/// Holding this ticket keeps the worktree's `starting_deps_installs` reservation active so no
/// second install can race between host validation/saving and [`Workspace::start_deps_retry`].
/// Dropping the ticket without starting releases the reservation and wakes waiters.
pub struct PreparedDepsRetry<'a> {
    guard: StartingDepsGuard<'a>,
    record: WorktreeRecord,
    project_root: PathBuf,
    plan: DepsInstallPlan,
}

impl std::fmt::Debug for PreparedDepsRetry<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedDepsRetry")
            .field("worktree_id", &self.record.worktree_id)
            .field("project_root", &self.project_root)
            .field("action_id", &self.plan.action.action_id())
            .finish()
    }
}

impl PreparedDepsRetry<'_> {
    /// The worktree record snapshotted after acquiring the reservation.
    pub fn record(&self) -> &WorktreeRecord {
        &self.record
    }

    /// The resolved project root for this dependency install.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }
}

/// Outcome of [`Workspace::prepare_deps_retry`].
#[derive(Debug)]
pub enum DepsRetryPrepare<'a> {
    /// All pre-flight checks passed and the worktree is reserved; call
    /// [`Workspace::start_deps_retry`] with the ticket to spawn the install.
    Ready(Box<PreparedDepsRetry<'a>>),
    /// The current automation policy does not auto-allow this install action (e.g. dial too low
    /// or install scripts require human approval). Nothing was started or reserved.
    PolicyRequired { action_id: String },
    /// No verified dependency install sandbox is available on this computer. Nothing was started.
    NoSandbox,
    /// An install is already starting or running for this worktree.
    AlreadyRunning,
    /// Dependencies are already installed for this worktree.
    AlreadyReady,
}

/// Outcome of [`Workspace::retry_deps_install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepsRetryResult {
    /// A sandboxed background install started.
    Started(Box<DepsRecord>),
    /// The current automation policy does not auto-allow this install action (e.g. dial too low
    /// or install scripts require human approval). Nothing was started.
    PolicyRequired { action_id: String },
    /// No verified dependency install sandbox is available on this computer. Nothing was started.
    NoSandbox,
    /// An install is already starting or running for this worktree.
    AlreadyRunning,
    /// Dependencies are already installed for this worktree.
    AlreadyReady,
}

struct StartingDepsGuard<'a> {
    ws: &'a Workspace,
    id: String,
}

impl Drop for StartingDepsGuard<'_> {
    fn drop(&mut self) {
        self.ws.starting_deps_installs().remove(&self.id);
        self.ws.notify_deps_done();
    }
}

struct FinalizingDepsGuard {
    ws: Arc<Workspace>,
    id: String,
}

impl Drop for FinalizingDepsGuard {
    fn drop(&mut self) {
        {
            let mut finalizing = self.ws.finalizing_deps_installs();
            if let Some(count) = finalizing.get_mut(&self.id) {
                if *count <= 1 {
                    finalizing.remove(&self.id);
                } else {
                    *count -= 1;
                }
            }
        }
        self.ws.notify_deps_done();
    }
}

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

/// Outcome of sharing installed dependencies into an ephemeral preview checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewDepShare {
    /// Relative dependency paths provisioned inside the preview checkout (must be removed on drop).
    pub entries: Vec<String>,
    /// Populated when sharing was skipped/aborted because the dependency tree hit a size or time
    /// limit (e.g. >200k entries or copy timeout), so visual verification skips rather than blocks.
    pub limit_exceeded: Option<String>,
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

    /// Configures worktree dependency provisioning hooks (runtime probe, CoW/link backend,
    /// policy decision resolver, and verified OS sandbox flag). Defaults to the real system
    /// implementations with deferred installs and `sandbox_write_confined = false`.
    pub fn set_deps_hooks(&self, hooks: DepsHooks) {
        *self.deps_hooks.lock().unwrap_or_else(|p| p.into_inner()) = hooks;
    }

    /// Configures the person-only provider for additional package install hosts. Must ONLY read
    /// person-managed daemon storage (never repository files or environment variables).
    pub fn set_install_hosts_provider(&self, provider: Option<InstallHostsProvider>) {
        self.install_hosts_provider
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .0 = provider;
    }

    fn install_hosts_provider_snapshot(&self) -> Option<InstallHostsProvider> {
        self.install_hosts_provider
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .0
            .clone()
    }

    /// True when the configured dependency hooks certify that child processes run inside a
    /// verified OS write sandbox preventing writes to the original checkout.
    pub fn deps_sandbox_write_confined(&self) -> bool {
        self.deps_hooks_snapshot().sandbox_write_confined
    }

    /// True when a verified OS sandbox is available to confine dependency installs to the
    /// worktree copy and its per-run scratch/cache folder.
    pub fn deps_install_sandbox_available(&self) -> bool {
        self.deps_hooks_snapshot()
            .install_sandbox
            .as_ref()
            .is_some_and(|sb| sb.supports_deps_install())
    }

    /// True when confined dependency installs also block localhost/loopback on this host
    /// (macOS Seatbelt: true; Linux bwrap: false).
    pub fn deps_install_blocks_loopback(&self) -> bool {
        self.deps_hooks_snapshot()
            .install_sandbox
            .as_ref()
            .is_some_and(|sb| sb.deps_install_blocks_loopback())
    }

    /// Shares a verified, isolated copy (CoW clone or private copy — never symlinks) of
    /// `project_root`'s installed dependencies into an ephemeral checkout (such as a
    /// verification worktree) when the checkout's manifest, lockfile, and runtime inputs
    /// match `project_root`.
    ///
    /// Returns the relative dependency paths created inside `checkout_path` so the caller can
    /// exclude them from clean-checkout checks and remove them before tearing down the
    /// checkout. Best-effort: returns an empty list when sharing is unneeded, does not match,
    /// or fails.
    pub fn share_deps_into_checkout(
        &self,
        project_root: &Path,
        checkout_path: &Path,
    ) -> Vec<String> {
        let hooks = self.deps_hooks_snapshot();
        let canonical_project = deps::canonical_project_path(project_root);
        let MatchEvaluation::Matched(plan) = deps::evaluate_match(
            &self.git,
            &canonical_project,
            checkout_path,
            None,
            hooks.runtime_probe.as_ref(),
        ) else {
            return Vec::new();
        };
        // Always pass `sandbox_write_confined = false` so verification commands run against
        // an isolated CoW clone or private copy and can never write through to `project_root`.
        match deps::execute_share(&plan, checkout_path, hooks.share_backend.as_ref(), false) {
            Ok(record) => record.dep_entries,
            Err(_) => Vec::new(),
        }
    }

    /// Shares dependencies into an ephemeral preview worktree with bounded time/size handling:
    /// - tries CoW clone first;
    /// - when CoW is unavailable and `prefer_link_without_cow` is `true` (e.g. sharing from the
    ///   implementation worktree rather than the user's main repo), creates a symlink/junction so
    ///   non-CoW filesystems (Windows NTFS, ext4) stay O(1) instead of copying `node_modules`;
    /// - when `prefer_link_without_cow` is `false`, bounds any private copy to `copy_deadline`;
    /// - reports `limit_exceeded` when a dependency-size or time limit prevented sharing, so
    ///   callers never turn a dependency-size limit into a blocking setup failure.
    pub fn share_deps_into_preview_checkout(
        &self,
        source_root: &Path,
        checkout_path: &Path,
        prefer_link_without_cow: bool,
        copy_deadline: Duration,
    ) -> PreviewDepShare {
        let hooks = self.deps_hooks_snapshot();
        let canonical_source = deps::canonical_project_path(source_root);
        let deadline = std::time::Instant::now() + copy_deadline;
        let plan = match deps::evaluate_match_bounded(
            &self.git,
            &canonical_source,
            checkout_path,
            None,
            hooks.runtime_probe.as_ref(),
            Some(deadline),
        ) {
            MatchEvaluation::Matched(plan) => plan,
            MatchEvaluation::NoMatch { reason, .. } => {
                // `evaluate_match_bounded` (including its lockless `NotNeeded` path) returns
                // `NoMatch` when the deadline passes or when a huge dependency tree (>200k
                // entries) trips `MAX_DEP_VERIFY_ENTRIES`. Whenever the deadline passed, always
                // report `limit_exceeded` so callers never turn a timeout into a blocking error.
                let timed_out = std::time::Instant::now() >= deadline;
                if timed_out {
                    return PreviewDepShare {
                        entries: Vec::new(),
                        limit_exceeded: Some(
                            "dependency verification exceeded time limit".to_owned(),
                        ),
                    };
                }
                if reason == NoMatchReason::InstallLockfileMismatch {
                    let detected = deps::detect_ecosystem(checkout_path);
                    let limit_hit = detected.ecosystem.needs_worktree_deps()
                        && deps::complete_install_entries(&canonical_source, detected.ecosystem)
                            .is_some();
                    if limit_hit {
                        return PreviewDepShare {
                            entries: Vec::new(),
                            limit_exceeded: Some(
                                "dependency tree exceeded verification/copy size limit".to_owned(),
                            ),
                        };
                    }
                }
                return PreviewDepShare::default();
            }
        };
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match deps::execute_share_bounded(
            &plan,
            checkout_path,
            hooks.share_backend.as_ref(),
            prefer_link_without_cow,
            Some(remaining),
        ) {
            Ok(record) => PreviewDepShare {
                entries: record.dep_entries,
                limit_exceeded: None,
            },
            Err(err) => {
                let msg = err.to_string();
                let is_limit = err.kind() == std::io::ErrorKind::TimedOut
                    || msg.contains("exceeds safe copy entry limit")
                    || msg.contains("exceeded time limit");
                PreviewDepShare {
                    entries: Vec::new(),
                    limit_exceeded: is_limit.then_some(msg),
                }
            }
        }
    }

    fn deps_hooks_snapshot(&self) -> DepsHooks {
        self.deps_hooks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn running_deps_installs(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, RunningDepsInstall>> {
        self.running_deps_installs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn starting_deps_installs(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
        self.starting_deps_installs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn finalizing_deps_installs(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.finalizing_deps_installs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn next_deps_install_gen(&self) -> u64 {
        self.deps_install_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    /// Wakes any thread waiting in [`Self::wait_for_pending_deps_install`].
    ///
    /// Lock-order rule: NEVER call this while holding `starting_deps_installs`,
    /// `running_deps_installs`, or `finalizing_deps_installs`. `wait_for_pending_deps_install`
    /// locks `deps_done` first and then inspects those maps; acquiring `deps_done` while holding
    /// any of them deadlocks.
    fn notify_deps_done(&self) {
        let (lock, cv) = &*self.deps_done;
        let _g = lock.lock().unwrap_or_else(|p| p.into_inner());
        cv.notify_all();
    }

    fn try_reserve_deps_install(&self, worktree_id: &str) -> Option<StartingDepsGuard<'_>> {
        let mut starting = self.starting_deps_installs();
        let running = self.running_deps_installs();
        let finalizing = self.finalizing_deps_installs();
        if running.contains_key(worktree_id)
            || finalizing.contains_key(worktree_id)
            || !starting.insert(worktree_id.to_owned())
        {
            return None;
        }
        Some(StartingDepsGuard {
            ws: self,
            id: worktree_id.to_owned(),
        })
    }

    /// True while a dependency install is currently starting, running, or finalizing for
    /// `worktree_id`.
    pub fn is_deps_install_running(&self, worktree_id: &str) -> bool {
        self.running_deps_installs().contains_key(worktree_id)
            || self.starting_deps_installs().contains(worktree_id)
            || self.finalizing_deps_installs().contains_key(worktree_id)
    }
    /// A worktree's own scratch folder: the agent's `TMPDIR` (and `TMP`/`TEMP` on Windows)
    /// while it works there. It sits in Tamma's worktree data, outside the checkout so git
    /// never sees it, is made private (0700) on first use, and is removed with the worktree.
    pub fn scratch_dir(&self, worktree_id: &str) -> Result<PathBuf> {
        if !plain_worktree_id(worktree_id) {
            return Err(crate::GitError::InvalidId(worktree_id.to_owned()));
        }
        tamma_core::private_dir::ensure_private_dir(&self.layout.root, &["scratch", worktree_id])
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::PermissionDenied => crate::GitError::UnsafePath(
                    self.layout
                        .root
                        .join("scratch")
                        .join(worktree_id)
                        .display()
                        .to_string(),
                ),
                _ => e.into(),
            })
    }

    /// Removes a worktree's scratch folder, if it has one. On Unix, uses directory-fd-anchored
    /// traversal (`O_DIRECTORY | O_NOFOLLOW`) and `unlinkat`, refusing symlinks at any ancestor.
    pub fn remove_scratch(&self, worktree_id: &str) {
        if !plain_worktree_id(worktree_id) {
            return;
        }
        let _ = tamma_core::private_dir::remove_private_dir(
            &self.layout.root,
            &["scratch", worktree_id],
        );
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
            let spawned = self.spawn_watcher("tamma-worktree-setup", move || {
                watch(ws, watcher_id, SETUP_TIMEOUT)
            });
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
        let (runtime_probe, share_backend, policy_allows, sandbox_write_confined) = (
            hooks.runtime_probe,
            hooks.share_backend,
            hooks.policy_allows,
            hooks.sandbox_write_confined,
        );
        let canonical_project = deps::canonical_project_path(project_root);
        let eval = deps::evaluate_match(
            &self.git,
            &canonical_project,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            runtime_probe.as_ref(),
        );
        match eval {
            MatchEvaluation::Matched(plan) => {
                let record = match deps::execute_share(
                    &plan,
                    &rec.worktree_path,
                    share_backend.as_ref(),
                    sandbox_write_confined,
                ) {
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
                            lockfile_rel: plan.lockfile_rel,
                            lockfile_sha256: plan.lockfile_sha256,
                            inputs_sha256: Some(plan.inputs_sha256),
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
                let record = DepsRecord::lockless(&rec.worktree_path, ecosystem);
                let _ = self.set_deps_record(&rec.worktree_id, record);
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
                    let record = if ecosystem.needs_worktree_deps() {
                        // Fail closed when a supported ecosystem has unreadable/symlinked inputs.
                        DepsRecord {
                            mode: DepsMode::None,
                            ecosystem,
                            outcome: DepsOutcome::Failed,
                            project_root: Some(canonical_project),
                            ..DepsRecord::default()
                        }
                    } else {
                        DepsRecord::not_needed(ecosystem)
                    };
                    let _ = self.set_deps_record(&rec.worktree_id, record);
                    return;
                };
                let _ = self.apply_install_plan(
                    rec,
                    &canonical_project,
                    &plan,
                    policy_allows.as_deref(),
                );
            }
        }
    }

    fn pending_record_from_plan(project_root: &Path, plan: &DepsInstallPlan) -> DepsRecord {
        DepsRecord {
            mode: DepsMode::None,
            ecosystem: plan.ecosystem,
            outcome: DepsOutcome::Pending,
            action_id: Some(plan.action.action_id().to_owned()),
            action_level: Some(plan.action.level()),
            script_packages: plan.script_packages,
            project_config_escalation: plan.project_config_escalation,
            lockfile_rel: Some(plan.lockfile_rel.clone()),
            lockfile_sha256: Some(plan.lockfile_sha256.clone()),
            inputs_sha256: Some(plan.inputs_sha256.clone()),
            plan_digest: Some(plan.plan_digest.clone()),
            planned_argv: plan.argv.clone(),
            dep_entries: Vec::new(),
            project_root: Some(project_root.to_path_buf()),
            linked_targets: Vec::new(),
            dep_bin_pins: std::collections::BTreeMap::new(),
            pending_reason: Some("awaiting_approval".into()),
            install_gen: None,
            blocked_hosts: Vec::new(),
            upstream_proxy_detected: false,
        }
    }

    fn spawn_watcher(
        &self,
        name: &str,
        watch: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<()>> {
        #[cfg(test)]
        if self.watcher_unavailable {
            return Err(std::io::Error::other("test watcher unavailable"));
        }
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(watch)
    }

    fn apply_install_plan(
        &self,
        rec: &WorktreeRecord,
        project_root: &Path,
        plan: &DepsInstallPlan,
        policy_allows: Option<&(dyn Fn(&str) -> bool + Send + Sync)>,
    ) -> Result<DepsRecord> {
        self.apply_install_plan_inner(rec, project_root, plan, policy_allows, false)
    }

    fn apply_install_plan_inner(
        &self,
        rec: &WorktreeRecord,
        project_root: &Path,
        plan: &DepsInstallPlan,
        policy_allows: Option<&(dyn Fn(&str) -> bool + Send + Sync)>,
        allow_unconfined: bool,
    ) -> Result<DepsRecord> {
        let mut record = Self::pending_record_from_plan(project_root, plan);

        let auto_allowed = policy_allows.is_some_and(|allows| allows(plan.action.action_id()));
        // Never auto-spawn an unconfined dependency install in the background: when no install
        // sandbox is available (Windows, old Linux, or failed sandbox startup), leave the plan
        // pending so the workflow asks the person on the computer first.
        if !auto_allowed || (!allow_unconfined && !self.deps_install_sandbox_available()) {
            self.set_deps_record(&rec.worktree_id, record.clone())?;
            return Ok(record);
        }

        // Only spawn asynchronously when we have a Weak<Workspace> handle to watch and enforce timeout.
        let Some(hooks) = self.setup.get() else {
            self.set_deps_record(&rec.worktree_id, record.clone())?;
            return Ok(record);
        };
        match self.spawn_deps_install(rec, project_root, plan, allow_unconfined) {
            Ok(spawned_install) => {
                // Serialize `gen_id` allocation, manifest `install_gen` persistence, and
                // `running_deps_installs` registration under the `running_deps_installs` lock
                // (lock order: `running_deps_installs` -> `manifest`), so a slower older
                // registration can NEVER overwrite a newer `install_gen` and strand `"installing"`.
                let Some(gen_id) = self.register_deps_install_with_spawned(
                    &rec.worktree_id,
                    spawned_install,
                    &mut record,
                )?
                else {
                    return Ok(record);
                };
                let ws = hooks.ws.clone();
                let id = rec.worktree_id.clone();
                let expected_digest = plan.plan_digest.clone();
                let mode_after = plan.mode_after_install;
                let spawned = self.spawn_watcher("tamma-worktree-deps", move || {
                    watch_deps_install(ws, id, gen_id, expected_digest, mode_after, SETUP_TIMEOUT);
                });
                if spawned.is_err() {
                    let removed = {
                        let mut running = self.running_deps_installs();
                        if running
                            .get(&rec.worktree_id)
                            .is_some_and(|r| r.gen_id == gen_id)
                        {
                            let entry = running.remove(&rec.worktree_id);
                            record.outcome = DepsOutcome::Failed;
                            record.pending_reason = None;
                            record.install_gen = None;
                            let _ = self.mutate(|m| {
                                if let Some(wt) = m.worktree_mut(&rec.worktree_id) {
                                    if wt.deps.as_ref().and_then(|d| d.install_gen) == Some(gen_id)
                                    {
                                        wt.deps = Some(record.clone());
                                        wt.updated_at = tamma_core::now_rfc3339();
                                    }
                                }
                                Ok(())
                            });
                            entry
                        } else {
                            None
                        }
                    };
                    if let Some(entry) = removed {
                        let _ = entry.terminate_and_release();
                    }
                    self.notify_deps_done();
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
                record.install_gen = None;
                self.set_deps_record(&rec.worktree_id, record.clone())?;
            }
        }
        Ok(record)
    }

    /// Atomically allocates the next monotonic `install_gen` (floored above any persisted
    /// `install_gen` on disk so daemon restarts always advance monotonically), persists `record`
    /// to the manifest, and inserts the running install into `running_deps_installs` while holding
    /// `running_deps_installs`. Kills any superseded child, stops its proxy, and releases its
    /// mount lease after releasing the lock.
    #[cfg(test)]
    fn register_deps_install(
        &self,
        worktree_id: &str,
        child: Child,
        record: &mut DepsRecord,
    ) -> Result<Option<u64>> {
        self.register_deps_install_with_spawned(
            worktree_id,
            SpawnedDepsInstall {
                child,
                proxy: None,
                mount_lease: None,
            },
            record,
        )
    }

    fn register_deps_install_with_spawned(
        &self,
        worktree_id: &str,
        spawned: SpawnedDepsInstall,
        record: &mut DepsRecord,
    ) -> Result<Option<u64>> {
        let mut running = self.running_deps_installs();
        let counter_gen = self.next_deps_install_gen();
        record.pending_reason = Some("installing".into());
        match allocate_and_persist_deps_install_gen(self, worktree_id, counter_gen, record) {
            Ok(Some(gen_id)) => {
                let prev = running.insert(worktree_id.to_owned(), spawned.into_running(gen_id));
                drop(running);
                if let Some(prev_entry) = prev {
                    let _ = prev_entry.terminate_and_release();
                }
                Ok(Some(gen_id))
            }
            Ok(None) => {
                drop(running);
                let _ = spawned.terminate_and_release();
                self.notify_deps_done();
                Ok(None)
            }
            Err(err) => {
                drop(running);
                let _ = spawned.terminate_and_release();
                self.notify_deps_done();
                Err(err)
            }
        }
    }

    /// Re-checks the worktree's lockfile, manifest, and ecosystem config/hook hashes at the start
    /// of a step. If any input changed while dependencies are cloned, linked, or pending, drops
    /// the old link/clone cleanly (failing closed on cleanup error) and switches to the install path.
    pub fn recheck_deps(&self, worktree_id: &str) -> Result<DepsRecheck> {
        let rec = self.get(worktree_id)?;
        let prev = rec.deps.clone();
        let det = deps::detect_ecosystem(&rec.worktree_path);
        let current_sha = det
            .lockfile_rel
            .as_deref()
            .and_then(|rel| deps::sha256_file(&rec.worktree_path, rel));
        let current_inputs_sha = if det.ecosystem.needs_worktree_deps() {
            deps::compute_inputs_sha256(
                &rec.worktree_path,
                det.ecosystem,
                det.lockfile_rel.as_deref(),
            )
        } else {
            None
        };

        let prev_ecosystem = prev.as_ref().map_or(Ecosystem::None, |d| d.ecosystem);
        let prev_lock_rel = prev.as_ref().and_then(|d| d.lockfile_rel.as_deref());
        let prev_lock_sha = prev.as_ref().and_then(|d| d.lockfile_sha256.as_deref());
        let prev_inputs_sha = prev.as_ref().and_then(|d| d.inputs_sha256.as_deref());
        let prev_mode = prev.as_ref().map_or(DepsMode::None, |d| d.mode);

        // Fail closed when a supported ecosystem has an unreadable or symlinked watched input file.
        let inputs_unreadable = det.ecosystem.needs_worktree_deps() && current_inputs_sha.is_none();

        let unchanged = !inputs_unreadable
            && prev_ecosystem == det.ecosystem
            && prev_lock_rel == det.lockfile_rel.as_deref()
            && prev_lock_sha == current_sha.as_deref()
            && (!det.ecosystem.needs_worktree_deps()
                || (prev_inputs_sha.is_some() && prev_inputs_sha == current_inputs_sha.as_deref()));
        if unchanged {
            return Ok(DepsRecheck::Unchanged(prev));
        }

        // Stop any in-flight install (child, proxy, then mount lease) for the stale inputs.
        // Drop the mutex guard BEFORE terminating or notifying!
        let stale_install = self.running_deps_installs().remove(worktree_id);
        if let Some(entry) = stale_install {
            let _ = entry.terminate_and_release();
            self.notify_deps_done();
        }

        // If deps were cloned or linked, drop the link/clone cleanly without touching the project
        // checkout. Fail closed and abort if cleanup fails (e.g. an escaping symlink ancestor).
        if matches!(prev_mode, DepsMode::Cloned | DepsMode::Linked) {
            if let Some(d) = &prev {
                for rel in &d.dep_entries {
                    if let Err(e) = deps::remove_worktree_dep_entry(&rec.worktree_path, rel) {
                        let failed = DepsRecord {
                            mode: prev_mode,
                            ecosystem: det.ecosystem,
                            outcome: DepsOutcome::Failed,
                            lockfile_rel: det.lockfile_rel.clone(),
                            lockfile_sha256: current_sha.clone(),
                            inputs_sha256: current_inputs_sha.clone(),
                            dep_entries: d.dep_entries.clone(),
                            project_root: d.project_root.clone(),
                            linked_targets: d.linked_targets.clone(),
                            ..DepsRecord::default()
                        };
                        let _ = self.set_deps_record(worktree_id, failed);
                        self.emit_deps_event(worktree_id);
                        return Err(crate::GitError::Io(e));
                    }
                }
            }
        }

        let hooks = self.deps_hooks_snapshot();
        let (runtime_probe, _share_backend, policy_allows) = (
            hooks.runtime_probe,
            hooks.share_backend,
            hooks.policy_allows,
        );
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

        // A manifest with no lockfile: nothing Tamma installs by itself (the agent installs what
        // it needs as a governed action).
        if det.lockfile_rel.is_none() {
            let record = DepsRecord::lockless(&rec.worktree_path, det.ecosystem);
            self.set_deps_record(worktree_id, record.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(DepsRecheck::Changed {
                dropped_previous: prev_mode,
                record,
                plan: None,
            });
        }

        let lockfile_changed = prev_ecosystem != det.ecosystem
            || prev_lock_rel != det.lockfile_rel.as_deref()
            || prev_lock_sha != current_sha.as_deref();
        let rt = runtime_probe.current_runtime(det.ecosystem);
        let target_os = rt.as_ref().map_or(std::env::consts::OS, |r| r.os.as_str());
        let target_arch = rt
            .as_ref()
            .map_or(std::env::consts::ARCH, |r| r.arch.as_str());
        let Some(plan) = deps::plan_install(
            &self.git,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            lockfile_changed,
            target_os,
            target_arch,
        ) else {
            let failed = DepsRecord {
                mode: DepsMode::None,
                ecosystem: det.ecosystem,
                outcome: DepsOutcome::Failed,
                lockfile_rel: det.lockfile_rel,
                lockfile_sha256: current_sha,
                inputs_sha256: current_inputs_sha,
                project_root: Some(project_root),
                ..DepsRecord::default()
            };
            self.set_deps_record(worktree_id, failed.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(DepsRecheck::Changed {
                dropped_previous: prev_mode,
                record: failed,
                plan: None,
            });
        };

        let record =
            self.apply_install_plan(&rec, &project_root, &plan, policy_allows.as_deref())?;
        self.emit_deps_event(worktree_id);
        Ok(DepsRecheck::Changed {
            dropped_previous: prev_mode,
            record,
            plan: Some(plan),
        })
    }

    /// Runs the planned dependency install synchronously ONLY when the live worktree inputs still
    /// produce the exact `expected_plan_digest` (or the stored `DepsRecord::plan_digest` when
    /// `expected_plan_digest` is `None`). If any manifest, lockfile, or package-manager config
    /// changed after approval, refuses to run and returns [`DepsInstallRun::PlanChanged`] with the
    /// newly planned pending record so the caller re-evaluates policy / re-asks the user.
    /// Executes the planned dependency install confined inside `tamma-sandbox`, verifying against
    /// `expected_plan_digest`. Fails closed if no install sandbox is available.
    pub fn run_deps_install_for_plan(
        &self,
        worktree_id: &str,
        expected_plan_digest: Option<&str>,
    ) -> Result<DepsInstallRun> {
        self.run_deps_install_inner(worktree_id, expected_plan_digest, false, &|| false)
    }

    /// Like [`Self::run_deps_install_for_plan`], stopping early if `cancel()` returns `true`
    /// while waiting for an in-flight install or while the install child is running.
    pub fn run_deps_install_for_plan_cancellable(
        &self,
        worktree_id: &str,
        expected_plan_digest: Option<&str>,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<DepsInstallRun> {
        self.run_deps_install_inner(worktree_id, expected_plan_digest, false, cancel)
    }

    /// Executes the planned dependency install WITHOUT `tamma-sandbox` confinement. Must ONLY be
    /// called after explicit computer-only human approval (when the install sandbox is unavailable
    /// or a locked install failed because of a private registry token / personal setting).
    pub fn run_deps_install_for_plan_unconfined(
        &self,
        worktree_id: &str,
        expected_plan_digest: Option<&str>,
    ) -> Result<DepsInstallRun> {
        self.run_deps_install_inner(worktree_id, expected_plan_digest, true, &|| false)
    }

    /// Like [`Self::run_deps_install_for_plan_unconfined`], stopping early if `cancel()` returns
    /// `true` while waiting for an in-flight install or while the install child is running.
    pub fn run_deps_install_for_plan_unconfined_cancellable(
        &self,
        worktree_id: &str,
        expected_plan_digest: Option<&str>,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<DepsInstallRun> {
        self.run_deps_install_inner(worktree_id, expected_plan_digest, true, cancel)
    }

    fn run_deps_install_inner(
        &self,
        worktree_id: &str,
        expected_plan_digest: Option<&str>,
        allow_unconfined: bool,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<DepsInstallRun> {
        // Determine the expected plan digest BEFORE waiting (matching the normal path: explicit
        // `expected_plan_digest`, else the worktree's stored `plan_digest`) so a waited-on install
        // with a different digest can never satisfy the Ready shortcut or mask plan drift.
        let initial_expected = match expected_plan_digest {
            Some(d) => Some(d.to_owned()),
            None => self.get(worktree_id)?.deps.and_then(|d| d.plan_digest),
        };

        // Reserve this worktree using the same in-flight lock checked by `retry_deps_install` so
        // two installs can never run concurrently in one worktree. If a retry or background
        // install is already in progress, wait for it instead of failing the step; use the Ready
        // shortcut ONLY when the finished install's `plan_digest` matches `initial_expected`.
        let _guard = loop {
            if cancel() {
                return Err(crate::GitError::Conflict(
                    "dependency install wait was cancelled".into(),
                ));
            }
            if let Some(guard) = self.try_reserve_deps_install(worktree_id) {
                break guard;
            }
            let outcome =
                self.wait_for_pending_deps_install_until(worktree_id, SETUP_TIMEOUT, cancel)?;
            if cancel() {
                return Err(crate::GitError::Conflict(
                    "dependency install wait was cancelled".into(),
                ));
            }
            if outcome == DepsOutcome::Ready {
                if let Some(deps) = self.get(worktree_id)?.deps {
                    if initial_expected
                        .as_deref()
                        .is_some_and(|exp| deps.plan_digest.as_deref() == Some(exp))
                    {
                        return Ok(DepsInstallRun::Completed(deps));
                    }
                }
            }
            if self.is_deps_install_running(worktree_id) {
                return Err(crate::GitError::Conflict(
                    "a dependency install is already running for this worktree".into(),
                ));
            }
        };

        let rec = self.get(worktree_id)?;
        let stored_deps = rec.deps.clone();
        let expected =
            initial_expected.or_else(|| stored_deps.as_ref().and_then(|d| d.plan_digest.clone()));
        let runtime_probe = self.deps_hooks_snapshot().runtime_probe;
        let det = deps::detect_ecosystem(&rec.worktree_path);
        if !det.ecosystem.needs_worktree_deps() || det.lockfile_rel.is_none() {
            let record = DepsRecord::lockless(&rec.worktree_path, det.ecosystem);
            self.set_deps_record(worktree_id, record.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(DepsInstallRun::Completed(record));
        }
        let rt = runtime_probe.current_runtime(det.ecosystem);
        let target_os = rt.as_ref().map_or(std::env::consts::OS, |r| r.os.as_str());
        let target_arch = rt
            .as_ref()
            .map_or(std::env::consts::ARCH, |r| r.arch.as_str());
        let project_root = stored_deps
            .as_ref()
            .and_then(|d| d.project_root.clone())
            .unwrap_or_else(|| rec.worktree_path.clone());
        let mid_run_change = stored_deps.as_ref().and_then(|d| d.action_id.as_deref())
            == Some(deps::DepsAction::Change.action_id());
        let Some(plan) = deps::plan_install(
            &self.git,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            mid_run_change,
            target_os,
            target_arch,
        ) else {
            let failed = DepsRecord {
                mode: DepsMode::None,
                ecosystem: det.ecosystem,
                outcome: DepsOutcome::Failed,
                lockfile_rel: det.lockfile_rel,
                project_root: Some(project_root),
                ..DepsRecord::default()
            };
            self.set_deps_record(worktree_id, failed.clone())?;
            self.emit_deps_event(worktree_id);
            return Ok(DepsInstallRun::Completed(failed));
        };

        // Never execute a plan whose digest differs from the approved/recorded plan snapshot!
        if let Some(expected_digest) = expected.as_deref() {
            if plan.plan_digest != expected_digest {
                let updated = Self::pending_record_from_plan(&project_root, &plan);
                self.set_deps_record(worktree_id, updated.clone())?;
                self.emit_deps_event(worktree_id);
                return Ok(DepsInstallRun::PlanChanged(updated));
            }
        }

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
            inputs_sha256: Some(plan.inputs_sha256.clone()),
            plan_digest: Some(plan.plan_digest.clone()),
            planned_argv: plan.argv.clone(),
            dep_entries: Vec::new(),
            project_root: Some(project_root.clone()),
            linked_targets: Vec::new(),
            dep_bin_pins: std::collections::BTreeMap::new(),
            pending_reason: None,
            install_gen: None,
            blocked_hosts: Vec::new(),
            upstream_proxy_detected: false,
        };

        match self.spawn_deps_install(&rec, &project_root, &plan, allow_unconfined) {
            Ok(mut spawned) => {
                let deadline = Instant::now() + SETUP_TIMEOUT;
                let mut was_cancelled = false;
                let ok = loop {
                    if cancel() {
                        was_cancelled = true;
                        kill_tree(&mut spawned.child);
                        break false;
                    }
                    match spawned.child.try_wait() {
                        Ok(Some(status)) => break status.success(),
                        Ok(None) if Instant::now() >= deadline => {
                            kill_tree(&mut spawned.child);
                            break false;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                        Err(_) => {
                            kill_tree(&mut spawned.child);
                            break false;
                        }
                    }
                };
                // Always kill and reap the process group first, then immediately stop the
                // per-install proxy so its one-time credential stops working, then release the
                // Linux bwrap mount lease last (on normal exit, timeout, error, AND cancel).
                let (blocked_hosts, upstream_proxy_detected) = spawned.terminate_and_release();
                if was_cancelled {
                    return Err(crate::GitError::Conflict(
                        "dependency install was cancelled".into(),
                    ));
                }
                if ok {
                    record.mode = plan.mode_after_install;
                    record.outcome = DepsOutcome::Ready;
                    record.dep_bin_pins = deps::compute_dep_bin_pins(&rec.worktree_path);
                    // Preserve any blocked optional-package sites as a quiet local notice.
                    if !blocked_hosts.is_empty() {
                        let names: Vec<String> = blocked_hosts
                            .iter()
                            .map(|b| format!("{}:{}", b.host, b.port))
                            .collect();
                        let _ = append_log(
                            &self.setup_log_path(worktree_id),
                            &format!(
                                "[tamma] note: install succeeded, but blocked {} optional site(s): {}\n",
                                names.len(),
                                names.join(", ")
                            ),
                            false,
                        );
                        record.blocked_hosts = blocked_hosts;
                    }
                } else {
                    record.blocked_hosts = blocked_hosts;
                    record.upstream_proxy_detected = upstream_proxy_detected;
                    if upstream_proxy_detected {
                        let _ = append_log(
                            &self.setup_log_path(worktree_id),
                            "[tamma] direct upstream connections failed while an outbound proxy is configured on this computer; Tamma's install proxy does not chain through a company outbound proxy yet\n",
                            false,
                        );
                    }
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
        Ok(DepsInstallRun::Completed(record))
    }

    /// Runs the planned dependency install synchronously, verifying against the stored plan digest.
    pub fn run_deps_install(&self, worktree_id: &str) -> Result<DepsRecord> {
        match self.run_deps_install_for_plan(worktree_id, None)? {
            DepsInstallRun::Completed(r) | DepsInstallRun::PlanChanged(r) => Ok(r),
        }
    }

    /// Pre-checks and reserves a sandboxed background dependency install retry for `worktree_id`
    /// without saving any hosts or spawning a child yet.
    ///
    /// Acquires the `starting_deps_installs` reservation first, re-reads the worktree record
    /// under it, and verifies Ready, ecosystem/plan, automation policy (`policy_allows`), install
    /// sandbox availability, and setup watcher availability. Returns a [`PreparedDepsRetry`]
    /// ticket whose drop releases the reservation automatically if the caller returns early.
    pub fn prepare_deps_retry(&self, worktree_id: &str) -> Result<DepsRetryPrepare<'_>> {
        let _ = self.get(worktree_id)?;
        let Some(guard) = self.try_reserve_deps_install(worktree_id) else {
            return Ok(DepsRetryPrepare::AlreadyRunning);
        };

        // Re-read after reserving so any install that just finished is observed before checks.
        let rec = self.get(worktree_id)?;
        let stored_deps = rec.deps.clone();
        if stored_deps
            .as_ref()
            .is_some_and(|d| d.outcome == DepsOutcome::Ready)
        {
            return Ok(DepsRetryPrepare::AlreadyReady);
        }

        let hooks = self.deps_hooks_snapshot();
        let det = deps::detect_ecosystem(&rec.worktree_path);
        if !det.ecosystem.needs_worktree_deps() || det.lockfile_rel.is_none() {
            return Err(crate::GitError::Conflict(
                "no dependency install is needed for this worktree".into(),
            ));
        }
        let rt = hooks.runtime_probe.current_runtime(det.ecosystem);
        let target_os = rt.as_ref().map_or(std::env::consts::OS, |r| r.os.as_str());
        let target_arch = rt
            .as_ref()
            .map_or(std::env::consts::ARCH, |r| r.arch.as_str());
        let project_root = stored_deps
            .as_ref()
            .and_then(|d| d.project_root.clone())
            .unwrap_or_else(|| rec.worktree_path.clone());
        let mid_run_change = stored_deps.as_ref().and_then(|d| d.action_id.as_deref())
            == Some(deps::DepsAction::Change.action_id());
        let Some(plan) = deps::plan_install(
            &self.git,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            mid_run_change,
            target_os,
            target_arch,
        ) else {
            return Err(crate::GitError::Conflict(
                "could not plan dependency install for this worktree".into(),
            ));
        };
        let auto_allowed = hooks
            .policy_allows
            .as_ref()
            .is_some_and(|allows| allows(plan.action.action_id()));
        if !auto_allowed {
            return Ok(DepsRetryPrepare::PolicyRequired {
                action_id: plan.action.action_id().to_owned(),
            });
        }
        if !self.deps_install_sandbox_available() {
            return Ok(DepsRetryPrepare::NoSandbox);
        }
        if self.setup.get().is_none() {
            return Err(crate::GitError::Conflict(
                "worktree setup watcher is unavailable".into(),
            ));
        }
        Ok(DepsRetryPrepare::Ready(Box::new(PreparedDepsRetry {
            guard,
            record: rec,
            project_root,
            plan,
        })))
    }

    /// Starts the sandboxed background dependency install for a previously reserved
    /// [`PreparedDepsRetry`] ticket.
    ///
    /// Re-checks live automation policy and install sandbox availability before mutating the
    /// worktree record: if the dial or sandbox changed between `prepare_deps_retry` and
    /// `start_deps_retry`, leaves the worktree's existing `DepsRecord` intact (so any blocked-site
    /// notice stays visible) and returns the matching refusal (`PolicyRequired` / `NoSandbox`).
    /// Returns an error if spawning or starting the watcher fails.
    pub fn start_deps_retry(&self, ticket: PreparedDepsRetry<'_>) -> Result<DepsRetryResult> {
        let _guard = ticket.guard;
        let hooks = self.deps_hooks_snapshot();
        let auto_allowed = hooks
            .policy_allows
            .as_ref()
            .is_some_and(|allows| allows(ticket.plan.action.action_id()));
        if !auto_allowed {
            return Ok(DepsRetryResult::PolicyRequired {
                action_id: ticket.plan.action.action_id().to_owned(),
            });
        }
        if !self.deps_install_sandbox_available() {
            return Ok(DepsRetryResult::NoSandbox);
        }
        let record = self.apply_install_plan(
            &ticket.record,
            &ticket.project_root,
            &ticket.plan,
            hooks.policy_allows.as_deref(),
        )?;
        self.emit_deps_event(&ticket.record.worktree_id);
        if record.outcome != DepsOutcome::Pending
            || record.pending_reason.as_deref() != Some("installing")
            || record.install_gen.is_none()
        {
            return Err(crate::GitError::Conflict(
                "dependency install could not start".into(),
            ));
        }
        Ok(DepsRetryResult::Started(Box::new(record)))
    }

    /// Re-runs the sandboxed background dependency install for a worktree (for example after the
    /// person adds a blocked package site in a standalone thread).
    ///
    /// Applies the exact same live plan, automation-policy (`policy_allows`), and install-sandbox
    /// checks as initial provisioning — never skipping the dial, script-approval requirements, or
    /// the sandbox. Refuses when the worktree does not exist, when an install is already running
    /// or starting for `worktree_id` (so a double-click starts at most one install), or when
    /// dependencies are already ready.
    pub fn retry_deps_install(&self, worktree_id: &str) -> Result<DepsRetryResult> {
        match self.prepare_deps_retry(worktree_id)? {
            DepsRetryPrepare::Ready(ticket) => self.start_deps_retry(*ticket),
            DepsRetryPrepare::PolicyRequired { action_id } => {
                Ok(DepsRetryResult::PolicyRequired { action_id })
            }
            DepsRetryPrepare::NoSandbox => Ok(DepsRetryResult::NoSandbox),
            DepsRetryPrepare::AlreadyRunning => Ok(DepsRetryResult::AlreadyRunning),
            DepsRetryPrepare::AlreadyReady => Ok(DepsRetryResult::AlreadyReady),
        }
    }

    /// Marks a pending dependency install as skipped (e.g., declined by the user).
    pub fn mark_deps_skipped(&self, worktree_id: &str) -> Result<DepsRecord> {
        let rec = self.get(worktree_id)?;
        let mut deps = rec.deps.unwrap_or_default();
        deps.outcome = DepsOutcome::Skipped;
        deps.pending_reason = None;
        deps.install_gen = None;
        self.set_deps_record(worktree_id, deps.clone())?;
        self.emit_deps_event(worktree_id);
        self.notify_deps_done();
        Ok(deps)
    }

    /// Marks a failed locked dependency install as awaiting computer-only approval to retry
    /// without the sandbox lock (for private registries or personal settings).
    pub fn mark_deps_awaiting_unconfined_approval(&self, worktree_id: &str) -> Result<DepsRecord> {
        let rec = self.get(worktree_id)?;
        let mut deps = rec.deps.unwrap_or_default();
        deps.outcome = DepsOutcome::Failed;
        deps.pending_reason = Some("awaiting_unconfined_approval".into());
        deps.install_gen = None;
        self.set_deps_record(worktree_id, deps.clone())?;
        self.emit_deps_event(worktree_id);
        Ok(deps)
    }

    /// Marks a failed sandboxed dependency install as awaiting computer-only approval for the
    /// hosts blocked by Tamma's per-install proxy.
    pub fn mark_deps_awaiting_blocked_host_approval(
        &self,
        worktree_id: &str,
        blocked_hosts: Vec<BlockedInstallHost>,
        upstream_proxy_detected: bool,
    ) -> Result<DepsRecord> {
        let rec = self.get(worktree_id)?;
        let mut deps = rec.deps.unwrap_or_default();
        deps.outcome = DepsOutcome::Failed;
        deps.pending_reason = Some("awaiting_blocked_host_approval".into());
        deps.install_gen = None;
        deps.blocked_hosts = blocked_hosts;
        deps.upstream_proxy_detected = upstream_proxy_detected;
        self.set_deps_record(worktree_id, deps.clone())?;
        self.emit_deps_event(worktree_id);
        Ok(deps)
    }

    /// Waits for an in-flight dependency install (background or synchronous) on `worktree_id`
    /// up to `timeout`.
    pub fn wait_for_pending_deps_install(
        &self,
        worktree_id: &str,
        timeout: Duration,
    ) -> Result<DepsOutcome> {
        self.wait_for_pending_deps_install_until(worktree_id, timeout, &|| false)
    }

    /// Waits for an in-flight dependency install on `worktree_id` up to `timeout`, waking at
    /// least every 100 ms to stop early when `cancel()` becomes `true` (e.g. run cancelled or
    /// daemon shutting down). Never holds `deps_done` while invoking `cancel()`.
    pub fn wait_for_pending_deps_install_until(
        &self,
        worktree_id: &str,
        timeout: Duration,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<DepsOutcome> {
        let deadline = Instant::now() + timeout;
        let (lock, cv) = &*self.deps_done;
        loop {
            if cancel() {
                break;
            }
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            if !self.is_deps_install_running(worktree_id) {
                break;
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let slice = rem.min(Duration::from_millis(100));
            let (g, _) = cv
                .wait_timeout(guard, slice)
                .unwrap_or_else(|p| p.into_inner());
            guard = g;
            let still_running = self.is_deps_install_running(worktree_id);
            drop(guard);
            if !still_running {
                break;
            }
        }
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
        allow_unconfined: bool,
    ) -> std::io::Result<SpawnedDepsInstall> {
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

        if !allow_unconfined {
            let sb = self
                .deps_hooks_snapshot()
                .install_sandbox
                .filter(|s| s.supports_deps_install())
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "dependency install sandbox is unavailable",
                    )
                })?;
            let scratch_path = scratch.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "worktree scratch folder unavailable for sandboxed dependency install",
                )
            })?;
            let host_provider = self.install_hosts_provider_snapshot();
            let allowed_hosts = collect_allowed_hosts(
                &rec.worktree_id,
                &rec.workflow_id,
                project_root,
                host_provider.as_deref(),
            );
            let proxy_cfg = InstallProxyConfig::new(allowed_hosts)
                .with_log_path(log_path.clone())
                .with_default_requester(program);
            let proxy = InstallProxy::start_for_sandbox(&sb, proxy_cfg).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("dependency install proxy failed to start: {e}"),
                )
            })?;
            let mut builder = tamma_sandbox::Policy::builder(
                tamma_sandbox::Purpose::DependencyInstall,
                tamma_sandbox::RunPaths {
                    run_root: rec.worktree_path.clone(),
                    scratch: scratch_path,
                    home: sb.home().to_path_buf(),
                    state_root: sb.state_root().to_path_buf(),
                },
            )
            .proxy_with_auth(
                proxy.port(),
                proxy.allowed_host_names(),
                proxy.auth_credentials().to_owned(),
            );
            #[cfg(target_os = "linux")]
            if let Some(net_id) = proxy.linux_proxy_network() {
                builder = builder.proxy_network(net_id);
            }
            if let Some(bin_dir) = resolved.parent() {
                if bin_dir.is_dir() && bin_dir != sb.home() && bin_dir != Path::new("/") {
                    builder = builder.read_only(bin_dir.to_path_buf());
                }
            }
            let policy = builder.build().map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("dependency install sandbox policy rejected: {e}"),
                )
            })?;
            let mut sc = sb.command(&policy, &resolved, args).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("dependency install sandbox unavailable: {e}"),
                )
            })?;
            // Use an anonymous pipe for stderr instead of passing the hidden `<state_root>` setup
            // log FD directly: Seatbelt denies `fstat` on FDs backed by hidden state-root files,
            // which causes Node.js (`npm`/`pnpm`/`yarn`) to abort during startup.
            sc.current_dir(tamma_core::paths::simplified(&rec.worktree_path))
                .stdin(Stdio::null())
                .stderr(Stdio::piped());
            for (k, v) in env {
                sc.env(k, v);
            }
            let verified = sc.spawn().map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("dependency install sandbox failed to start: {e}"),
                )
            })?;
            let (mut child, mut stdout, _receipt, mount_lease) = verified.into_parts();
            // Drain both stderr and stdout pipes until EOF so the installer never blocks on a
            // full pipe buffer or hits EPIPE. Note: if a background descendant outlives the
            // install and keeps a pipe FD open, its drain thread stays alive until that child
            // exits (same as stdout; `kill_tree` tears down the process group when the install
            // ends). If cloning the log handle fails, drain into `io::sink()` instead of dropping
            // the pipe.
            if let Some(mut stderr) = child.stderr.take() {
                let err_log = log.try_clone().ok();
                let spawned = std::thread::Builder::new()
                    .name("tamma-deps-stderr".into())
                    .spawn(move || match err_log {
                        Some(mut dst) => {
                            let _ = std::io::copy(&mut stderr, &mut dst);
                        }
                        None => {
                            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
                        }
                    });
                if spawned.is_err() {
                    kill_tree(&mut child);
                    proxy.stop();
                    drop(proxy);
                    drop(mount_lease);
                    return Err(std::io::Error::other(
                        "could not start stderr drain thread for dependency install",
                    ));
                }
            }
            // Drain the probe's stdout pipe into the setup log so the installer never blocks on
            // a full pipe buffer (same background-child lifetime note as stderr above).
            let stdout_spawned = std::thread::Builder::new()
                .name("tamma-deps-stdout".into())
                .spawn(move || {
                    let mut log = log;
                    let _ = std::io::copy(&mut stdout, &mut log);
                });
            if stdout_spawned.is_err() {
                kill_tree(&mut child);
                proxy.stop();
                drop(proxy);
                drop(mount_lease);
                return Err(std::io::Error::other(
                    "could not start stdout drain thread for dependency install",
                ));
            }
            return Ok(SpawnedDepsInstall {
                child,
                proxy: Some(proxy),
                mount_lease: Some(mount_lease),
            });
        }

        let mut cmd = Cmd::new(&resolved);
        cmd.act_as("deps.install");
        cmd.args(args)
            .current_dir(tamma_core::paths::simplified(&rec.worktree_path))
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // The package manager may have just been installed or updated.
        let child = cmd.spawn_retrying()?;
        Ok(SpawnedDepsInstall {
            child,
            proxy: None,
            mount_lease: None,
        })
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
        let deps_entry = self.running_deps_installs().remove(worktree_id);
        if let Some(entry) = deps_entry {
            let _ = entry.terminate_and_release();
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
fn shell(command: &str) -> Cmd {
    let mut cmd = Cmd::new("/bin/sh");
    cmd.arg("-c").arg(command).process_group(0);
    cmd
}

#[cfg(windows)]
fn shell(command: &str) -> Cmd {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Cmd::new("cmd");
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
fn watch(ws: Weak<Workspace>, id: String, timeout: Duration) {
    let deadline = Instant::now() + timeout;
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
            Some((outcome, _kill, child)) => {
                // Always kill the process group after exit so background processes spawned by
                // install scripts cannot outlive the install.
                if let Some(mut child) = child {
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

enum WatchDepsStep {
    Aborted,
    Done(
        Outcome,
        Option<Box<RunningDepsInstall>>,
        FinalizingDepsGuard,
    ),
    Continue,
}

fn watch_deps_install(
    ws: Weak<Workspace>,
    id: String,
    gen_id: u64,
    expected_plan_digest: String,
    mode_after_install: DepsMode,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    let (ws, outcome, blocked_hosts, upstream_proxy_detected, _finalizing_guard) = loop {
        let Some(ws) = ws.upgrade() else { return };
        let step = {
            let mut running = ws.running_deps_installs();
            match running.get_mut(&id) {
                // Entry was removed or superseded by a newer install/recheck: exit AFTER
                // dropping `running_deps_installs` (never call `notify_deps_done` under the lock).
                None => WatchDepsStep::Aborted,
                Some(entry) if entry.gen_id != gen_id => WatchDepsStep::Aborted,
                Some(entry) => {
                    let step = match entry.child.try_wait() {
                        Ok(Some(status)) => Some(Outcome::Exited(status)),
                        Ok(None) if Instant::now() >= deadline => Some(Outcome::TimedOut),
                        Ok(None) => None,
                        Err(_) => Some(Outcome::WaitFailed),
                    };
                    match step {
                        Some(outcome) => {
                            // Hand off seamlessly from `running_deps_installs` into
                            // `finalizing_deps_installs` (lock order: `running` -> `finalizing`)
                            // so no waiter can wake up and read a stale `Pending` record before
                            // `finalize_deps_install_record` persists the outcome.
                            {
                                let mut finalizing = ws.finalizing_deps_installs();
                                *finalizing.entry(id.clone()).or_insert(0) += 1;
                            }
                            let guard = FinalizingDepsGuard {
                                ws: Arc::clone(&ws),
                                id: id.clone(),
                            };
                            WatchDepsStep::Done(outcome, running.remove(&id).map(Box::new), guard)
                        }
                        None => WatchDepsStep::Continue,
                    }
                }
            }
        };
        match step {
            WatchDepsStep::Aborted => {
                ws.notify_deps_done();
                return;
            }
            WatchDepsStep::Done(outcome, entry, finalizing_guard) => {
                // Always kill and reap the process group first, then stop the per-install proxy,
                // then release any Linux bwrap mount lease once bwrap has been reaped.
                let (blocked, upstream) = match entry {
                    Some(entry) => entry.terminate_and_release(),
                    None => (Vec::new(), false),
                };
                break (ws, outcome, blocked, upstream, finalizing_guard);
            }
            WatchDepsStep::Continue => {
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
    if outcome.ok() && !blocked_hosts.is_empty() {
        let names: Vec<String> = blocked_hosts
            .iter()
            .map(|b| format!("{}:{}", b.host, b.port))
            .collect();
        let _ = append_log(
            &ws.setup_log_path(&id),
            &format!(
                "[tamma] note: install succeeded, but blocked {} optional site(s): {}\n",
                names.len(),
                names.join(", ")
            ),
            false,
        );
    }
    if !outcome.ok() && upstream_proxy_detected {
        let _ = append_log(
            &ws.setup_log_path(&id),
            "[tamma] direct upstream connections failed while an outbound proxy is configured on this computer; Tamma's install proxy does not chain through a company outbound proxy yet\n",
            false,
        );
    }
    let updated = finalize_deps_install_record(
        &ws,
        &id,
        gen_id,
        &expected_plan_digest,
        mode_after_install,
        &outcome,
        blocked_hosts,
        upstream_proxy_detected,
    );
    if updated {
        ws.emit_deps_event(&id);
    }
    // Dropping `_finalizing_guard` clears `finalizing_deps_installs` and calls `notify_deps_done`.
    drop(_finalizing_guard);
}

/// Atomically computes `next_gen = existing.saturating_add(1).max(counter_gen)` inside
/// `Workspace::mutate`, updates `record.install_gen`, advances the in-memory counter, and
/// persists `record`. Guarantees monotonic generation progress even across daemon restarts where
/// an older on-disk `install_gen` could otherwise exceed a fresh counter.
fn allocate_and_persist_deps_install_gen(
    ws: &Workspace,
    worktree_id: &str,
    counter_gen: u64,
    record: &mut DepsRecord,
) -> Result<Option<u64>> {
    let mut assigned = None;
    ws.mutate(|m| {
        let Some(rec) = m.worktree_mut(worktree_id) else {
            return Ok(());
        };
        let existing = rec.deps.as_ref().and_then(|d| d.install_gen).unwrap_or(0);
        let next_gen = existing.saturating_add(1).max(counter_gen);
        record.install_gen = Some(next_gen);
        rec.deps = Some(record.clone());
        rec.updated_at = tamma_core::now_rfc3339();
        assigned = Some(next_gen);
        Ok(())
    })?;
    if let Some(gen_id) = assigned {
        ws.deps_install_gen
            .fetch_max(gen_id, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(assigned)
}

/// Atomically transitions a worktree's `DepsRecord` out of `"installing"` ONLY if it still
/// matches the exact `(gen_id, expected_plan_digest, "installing")` tuple that this watcher
/// started for. Prevents a stale watcher from marking a newer install of the same plan as `Ready`.
#[allow(clippy::too_many_arguments)]
fn finalize_deps_install_record(
    ws: &Workspace,
    id: &str,
    gen_id: u64,
    expected_plan_digest: &str,
    mode_after_install: DepsMode,
    outcome: &Outcome,
    blocked_hosts: Vec<BlockedInstallHost>,
    upstream_proxy_detected: bool,
) -> bool {
    let mut updated = false;
    let _ = ws.mutate(|m| {
        let Some(rec) = m.worktree_mut(id) else {
            return Ok(());
        };
        let Some(deps) = rec.deps.as_mut() else {
            return Ok(());
        };
        if deps.install_gen != Some(gen_id)
            || deps.plan_digest.as_deref() != Some(expected_plan_digest)
            || deps.pending_reason.as_deref() != Some("installing")
        {
            return Ok(());
        }
        if outcome.ok() {
            // Re-verify live inputs did not drift while the background install ran.
            let live_inputs = deps::compute_inputs_sha256(
                &rec.worktree_path,
                deps.ecosystem,
                deps.lockfile_rel.as_deref(),
            );
            if live_inputs.is_some() && live_inputs == deps.inputs_sha256 {
                deps.mode = mode_after_install;
                deps.outcome = DepsOutcome::Ready;
                deps.dep_bin_pins = deps::compute_dep_bin_pins(&rec.worktree_path);
                deps.pending_reason = None;
                deps.install_gen = None;
                // Keep any blocked optional-package sites as a quiet local notice.
                deps.blocked_hosts = blocked_hosts.clone();
                deps.upstream_proxy_detected = false;
            } else {
                // Inputs drifted during background install: never mark Ready!
                deps.outcome = DepsOutcome::Pending;
                deps.pending_reason = Some("awaiting_approval".into());
                deps.install_gen = None;
            }
        } else {
            deps.outcome = DepsOutcome::Failed;
            deps.pending_reason = None;
            deps.install_gen = None;
            deps.blocked_hosts = blocked_hosts.clone();
            deps.upstream_proxy_detected = upstream_proxy_detected;
        }
        rec.updated_at = tamma_core::now_rfc3339();
        updated = true;
        Ok(())
    });
    updated
}

fn kill_tree(child: &mut Child) {
    crate::runner::kill_tree(child);
}

fn plain_worktree_id(worktree_id: &str) -> bool {
    !worktree_id.is_empty()
        && worktree_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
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

    #[test]
    fn stale_watcher_gen_cannot_overwrite_newer_install_of_same_plan() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonicalize");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        let git = crate::Git::system().expect("git");
        let run_git = |args: &[&str]| {
            let out = git.cmd(&repo).args(args).run().expect("git cmd");
            assert_eq!(out.code, Some(0), "git {args:?} failed");
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.invalid"]);
        run_git(&["config", "user.name", "Test"]);
        std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).expect("write pkg");
        std::fs::write(
            repo.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
        )
        .expect("write lock");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-m", "init"]);

        let ws = Workspace::open(crate::WorkspaceConfig::new(base.join("home/worktrees")))
            .expect("open ws");
        let rec = ws
            .create(&crate::CreateRequest {
                repo_path: repo,
                workflow_id: "wf-gen-race".into(),
                base_ref: "main".into(),
                mode: crate::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .expect("create wt");

        let inputs_sha = deps::compute_inputs_sha256(
            &rec.worktree_path,
            Ecosystem::Npm,
            Some("package-lock.json"),
        )
        .expect("inputs sha");
        let same_digest = "same-plan-digest-for-gen-race";
        ws.set_deps_record(
            &rec.worktree_id,
            DepsRecord {
                mode: DepsMode::None,
                ecosystem: Ecosystem::Npm,
                outcome: DepsOutcome::Pending,
                lockfile_rel: Some("package-lock.json".into()),
                inputs_sha256: Some(inputs_sha),
                plan_digest: Some(same_digest.into()),
                pending_reason: Some("installing".into()),
                install_gen: Some(2),
                ..DepsRecord::default()
            },
        )
        .expect("set deps");

        #[cfg(unix)]
        let ok_status = {
            use std::os::unix::process::ExitStatusExt as _;
            std::process::ExitStatus::from_raw(0)
        };
        #[cfg(windows)]
        let ok_status = {
            use std::os::windows::process::ExitStatusExt as _;
            std::process::ExitStatus::from_raw(0)
        };
        let ok_outcome = Outcome::Exited(ok_status);

        // Stale watcher (gen 1) finishing for the SAME plan_digest must NOT overwrite gen 2!
        assert!(!finalize_deps_install_record(
            &ws,
            &rec.worktree_id,
            1,
            same_digest,
            DepsMode::Installed,
            &ok_outcome,
            Vec::new(),
            false,
        ));
        let after_stale = ws
            .get(&rec.worktree_id)
            .expect("get wt")
            .deps
            .expect("deps");
        assert_eq!(after_stale.outcome, DepsOutcome::Pending);
        assert_eq!(after_stale.pending_reason.as_deref(), Some("installing"));
        assert_eq!(after_stale.install_gen, Some(2));

        // Current watcher (gen 2) transitions to Ready and clears install_gen.
        assert!(finalize_deps_install_record(
            &ws,
            &rec.worktree_id,
            2,
            same_digest,
            DepsMode::Installed,
            &ok_outcome,
            Vec::new(),
            false,
        ));
        let after_current = ws
            .get(&rec.worktree_id)
            .expect("get wt")
            .deps
            .expect("deps");
        assert_eq!(after_current.outcome, DepsOutcome::Ready);
        assert_eq!(after_current.mode, DepsMode::Installed);
        assert_eq!(after_current.pending_reason, None);
        assert_eq!(after_current.install_gen, None);

        // Daemon restart monotonicity: even after reopening `Workspace` (fresh process counter) or
        // passing a low counter value (1) while disk holds `install_gen = Some(42)`, allocation
        // strictly advances past the persisted floor (`43`).
        ws.set_deps_record(
            &rec.worktree_id,
            DepsRecord {
                mode: DepsMode::None,
                ecosystem: Ecosystem::Npm,
                outcome: DepsOutcome::Pending,
                pending_reason: Some("installing".into()),
                install_gen: Some(42),
                ..DepsRecord::default()
            },
        )
        .expect("persist gen 42");
        let mut restart_rec = DepsRecord {
            mode: DepsMode::None,
            ecosystem: Ecosystem::Npm,
            outcome: DepsOutcome::Pending,
            pending_reason: Some("installing".into()),
            ..DepsRecord::default()
        };
        let allocated =
            allocate_and_persist_deps_install_gen(&ws, &rec.worktree_id, 1, &mut restart_rec)
                .expect("allocate after crash");
        assert_eq!(allocated, Some(43));
        assert_eq!(restart_rec.install_gen, Some(43));
        assert_eq!(
            ws.get(&rec.worktree_id)
                .expect("get wt")
                .deps
                .expect("deps")
                .install_gen,
            Some(43)
        );

        // Freshly reopened `Workspace` also seeds its atomic counter from disk (>= 43 -> next 44).
        let reopened = Workspace::open(crate::WorkspaceConfig::new(base.join("home/worktrees")))
            .expect("reopen ws");
        assert_eq!(reopened.next_deps_install_gen(), 44);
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

    #[test]
    fn preview_dep_share_reports_limit_exceeded_on_lockless_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src-proj");
        let dst = tmp.path().join("preview-wt");
        std::fs::create_dir_all(src.join("node_modules/a")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        // Lockless package.json (no lockfile) so `evaluate_match_bounded` takes the
        // `evaluate_lockless_match_bounded` (`NoMatchReason::NotNeeded`) path.
        std::fs::write(
            src.join("package.json"),
            r#"{"name":"app","dependencies":{"a":"1.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(
            dst.join("package.json"),
            r#"{"name":"app","dependencies":{"a":"1.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(src.join("node_modules/.package-lock.json"), "{}").unwrap();

        let ws = Workspace::open(crate::WorkspaceConfig::new(tmp.path().join("ws"))).unwrap();
        let share = ws.share_deps_into_preview_checkout(&src, &dst, true, Duration::ZERO);
        assert!(
            share
                .limit_exceeded
                .as_deref()
                .is_some_and(|s| s.contains("time limit")),
            "lockless timeout must set limit_exceeded: {share:?}"
        );
    }
}

#[cfg(test)]
#[path = "setup_timeout_tests.rs"]
mod timeout_tests;
