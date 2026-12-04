//! The [`Workflows`] service: the single owner of the workflow database, the outbox drain,
//! the effect ports and restart recovery. Every public operation is synchronous (the daemon
//! calls it from blocking threads); database transactions are short and never span an effect.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;
use tamma_core::{ErrorCode, RequestDigest};
use tamma_providers::clock::{Clock, SystemClock};

use crate::error::{Result, WorkflowError};

/// One per Tamma AI run: the engine it started on (see [`Workflows::record_tamma_ai_engine`]).
pub const TAMMA_AI_RUN_ENGINE: &str = "TAMMA_AI.RUN.ENGINE";
use crate::events::{self, EventSink};
use crate::ports::{
    Agent, ChatModel, CommandRunner, Forge, Implementer, LocalChat, NoForge, ProcessRunner,
    UnavailableAgent, UnavailableImplementer,
};

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Read-only link between a managed worktree and its owning workflow run (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeWorkflowLink {
    pub run_id: String,
    pub project_id: Option<String>,
    pub pr_number: Option<u64>,
    pub pr_url: Option<String>,
}

fn extract_recorded_pr(outputs: &Value) -> (Option<u64>, Option<String>) {
    let candidates = [
        outputs.get("merge").and_then(|m| m.get("pr")),
        outputs.get("pr").and_then(|r| r.get("pr")),
        outputs.get("pr"),
    ];
    for candidate in candidates.into_iter().flatten() {
        if !candidate.is_object() {
            continue;
        }
        let number = candidate["number"].as_u64().filter(|&n| n > 0);
        let url = candidate["url"]
            .as_str()
            .filter(|u| !u.is_empty())
            .map(str::to_owned);
        if number.is_some() || url.is_some() {
            return (number, url);
        }
    }
    (None, None)
}

/// Bounded retry/round budgets (structural policy, recorded per lifecycle run).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Repair turns after an invalid production (inner repair ring).
    pub max_repairs: u32,
    /// Revise → validate → review rounds after "request changes".
    pub max_rounds: u32,
    /// Fix → re-verify attempts after a failing local test run.
    pub max_fix_attempts: u32,
    /// Hard timeout of one local test command.
    pub test_timeout: Duration,
    /// Queued occurrences per schedule under `queue_one`.
    pub max_queued_occurrences: u32,
    /// Grace window: a cron occurrence older than this when evaluated is "missed".
    pub misfire_grace_ms: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_repairs: 2,
            max_rounds: 2,
            max_fix_attempts: 2,
            test_timeout: Duration::from_secs(600),
            max_queued_occurrences: 1,
            misfire_grace_ms: 60_000,
        }
    }
}

/// Effect ports used by the runtime.
#[derive(Debug, Clone)]
pub struct Ports {
    pub decisions: Arc<dyn tamma_decide::DecisionEngine>,
    pub agent: Arc<dyn Agent>,
    pub implementer: Arc<dyn Implementer>,
    pub runner: Arc<dyn CommandRunner>,
    pub forge: Arc<dyn Forge>,
    /// The resident orchestrator's chat model.
    pub chat: Arc<dyn ChatModel>,
    /// Daemon-managed Git worktrees (`None` when system git is unavailable).
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    /// Provider accounts, quotas and costs for the orchestrator's read tools.
    pub hub: Option<Arc<tamma_providers::ProviderHub>>,
    /// Native runtime hosting the headless browser broker for visual UI verification.
    pub native: Option<Arc<tamma_computer_use::NativeRuntime>>,
    /// Per-daemon registry where spawned workflow commands and preview servers register their PIDs.
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    /// Runs the requirements stages' model turns (`product_owner` cells).
    pub requirements: Arc<dyn crate::requirements::stages::RequirementsModel>,
    /// Runs debug and coding stage turns. `None`: implement stages keep their own loop.
    pub dev_agent: Option<Arc<dyn crate::devruns::stages::DevAgent>>,
}

impl Ports {
    pub fn with_agent_pids(agent_pids: tamma_core::agent_pids::AgentPidRegistry) -> Self {
        Ports {
            decisions: Arc::new(tamma_decide::RulesEngine),
            agent: Arc::new(UnavailableAgent),
            implementer: Arc::new(UnavailableImplementer),
            runner: Arc::new(ProcessRunner::new(agent_pids.clone())),
            forge: Arc::new(NoForge),
            chat: Arc::new(LocalChat),
            workspace: None,
            hub: None,
            native: None,
            agent_pids,
            requirements: Arc::new(crate::requirements::stages::UnavailableRequirementsModel),
            dev_agent: None,
        }
    }
}

/// Named crash points for fault-injection tests. Arming a point makes the next pass through it
/// fail *as if the daemon died there*: everything committed before it stays committed.
#[derive(Debug, Default)]
pub struct Faults {
    armed: Mutex<HashMap<String, u32>>,
}

/// Every supported fault point.
pub const FAULT_POINTS: &[&str] = &[
    "lifecycle.produce.after_commit",
    "lifecycle.validate.after_commit",
    "lifecycle.review.after_commit",
    "lifecycle.accept.after_open",
    "workflow.stage.after_commit",
    "effect.after_dispatch",
    "schedule.after_claim",
    "cancel.remote_check",
];

impl Faults {
    pub fn new() -> Arc<Self> {
        Arc::new(Faults::default())
    }

    /// Fails the next `times` passes through `point`.
    pub fn arm(&self, point: &str, times: u32) {
        lock(&self.armed).insert(point.to_owned(), times);
    }

    pub fn clear(&self) {
        lock(&self.armed).clear();
    }

    /// How many armed passes through `point` have not fired yet.
    pub fn remaining(&self, point: &str) -> u32 {
        lock(&self.armed).get(point).copied().unwrap_or(0)
    }

    pub(crate) fn hit(&self, point: &str) -> Result<()> {
        let mut armed = lock(&self.armed);
        match armed.get_mut(point) {
            Some(n) if *n > 0 => {
                *n -= 1;
                Err(WorkflowError::coded(
                    ErrorCode::Internal,
                    "FAULT.INJECTED",
                    format!("injected fault at {point}"),
                ))
            }
            _ => Ok(()),
        }
    }
}

/// Construction parameters.
#[derive(Debug, Clone)]
pub struct WorkflowsConfig {
    /// `TAMMA_HOME/workflows`.
    pub dir: PathBuf,
    pub ports: Ports,
    pub clock: Arc<dyn Clock>,
    pub faults: Arc<Faults>,
    pub limits: Limits,
    /// Drive recovered workflows during [`Workflows::recover`].
    pub resume_on_recover: bool,
    /// The requirements stage in front of work requests.
    pub requirements: crate::requirements::RequirementsConfig,
    /// Debug and coding runs behind implement stages.
    pub devruns: crate::devruns::DevRunsConfig,
}

impl WorkflowsConfig {
    pub fn new(dir: PathBuf, agent_pids: tamma_core::agent_pids::AgentPidRegistry) -> Self {
        WorkflowsConfig {
            dir,
            ports: Ports::with_agent_pids(agent_pids),
            clock: Arc::new(SystemClock),
            faults: Faults::new(),
            limits: Limits::default(),
            resume_on_recover: true,
            requirements: crate::requirements::RequirementsConfig::default(),
            devruns: crate::devruns::DevRunsConfig::default(),
        }
    }

    pub fn for_state_root(
        root: &tamma_core::StateRoot,
        agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    ) -> Self {
        Self::new(root.path().join("workflows"), agent_pids)
    }
}

/// Asks the host to drive a workflow in the background (the daemon spawns a blocking task).
pub type ProjectFolder = Arc<dyn Fn(&str) -> Result<Option<PathBuf>> + Send + Sync>;
/// Every repository folder a project tracks.
pub type ProjectRepos = Arc<dyn Fn(&str) -> Result<Vec<PathBuf>> + Send + Sync>;
pub type ProjectConfig = Arc<dyn Fn(&std::path::Path) -> Result<Value> + Send + Sync>;

pub type Kicker = Arc<dyn Fn(String) + Send + Sync>;
/// Asks the host to wake a receiving project's Tamma for a peer message in the background.
pub type PeerWaker = Arc<dyn Fn(String, String) + Send + Sync>;

/// Whether a remote cell run still exists on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellRunPresence {
    /// The cell still has this run (active, waiting, or completed normally).
    Exists,
    /// The cell explicitly reported the run is gone (expired after retention or unknown).
    Missing,
    /// Could not determine presence (offline or transient outage); leave local markers alone.
    Unknown,
}

/// Remote playbook execution through the host. Only the explicitly submitted request
/// crosses the service boundary. The repository path stays with the local executor.
pub trait CloudPlanner: Send + Sync {
    fn enabled(&self) -> Result<bool>;
    fn validate_request(&self, request: &str) -> Result<()>;
    fn start(&self, workflow: &crate::engine::WorkflowRow, playbook: &str) -> Result<String>;
    fn status(&self, run_id: &str) -> Result<String>;
    fn cancel(&self, run_id: &str) -> Result<()>;
    /// Checks whether `run_id` still exists on the remote cell or has expired/been purged.
    fn cell_run_presence(&self, _run_id: &str) -> Result<CellRunPresence> {
        Ok(CellRunPresence::Unknown)
    }
}

/// What a cancelled debug or coding run wakes: (the work run, the coding run of a hand-off).
pub(crate) type WakeTargets = (Option<String>, Option<String>);

/// The workflow runtime.
pub struct Workflows {
    conn: Mutex<Connection>,
    sink: EventSink,
    flush_lock: Mutex<()>,
    pub(crate) cfg: WorkflowsConfig,
    /// Workflows being driven → "another drive was requested meanwhile".
    pub(crate) driving: Mutex<HashMap<String, bool>>,
    /// Signalled whenever a driver releases its claim (synchronous callers wait on it).
    pub(crate) drive_done: Condvar,
    /// Cancelled debug and coding runs whose waiter wakes once the run's driver stops: the
    /// driver's run id → (the work run, the coding run) to wake. Changed only under `driving`.
    pub(crate) devrun_wake_on_exit: Mutex<HashMap<String, WakeTargets>>,
    /// The step briefs of debug and coding runs on Tamma AI, by run id: RAM only (a server
    /// directive's brief is never stored); after a restart the local policy's brief stands in.
    pub(crate) dev_briefs: Mutex<HashMap<String, String>>,
    /// What Tamma AI steps measured, for the runs' evidence folders: RAM only.
    pub(crate) live_evidence: crate::evidence::LiveEvidence,
    /// Issue-cycle coding children this process is driving, by `work id \n work stage` → a
    /// stop was asked. A child row that is not here after a restart is an orphan (its parent
    /// on Tamma AI was interrupted) and `devruns.resume` ends it.
    pub(crate) live_children: Mutex<HashMap<String, bool>>,
    /// Test harnesses only (`test-fixtures`): a caller's test command counts as the person's
    /// own on an engine with no test command card. Never set in the daemon or Desktop.
    caller_test_command_confirmed: std::sync::atomic::AtomicBool,
    pub(crate) project_folder: Mutex<Option<ProjectFolder>>,
    /// The folder of a project that is still registered (no fallback to past runs).
    pub(crate) registered_project: Mutex<Option<ProjectFolder>>,
    pub(crate) project_repos: Mutex<Option<ProjectRepos>>,
    /// Projects and threads for the hand-off tools (installed by the host).
    pub(crate) project_host: Mutex<Option<Arc<dyn crate::handoff::ProjectHost>>>,
    pub(crate) project_config: Mutex<Option<ProjectConfig>>,
    /// Records the person's answer to the test command question (installed by the host).
    pub(crate) test_command_store: Mutex<Option<crate::test_command::TestCommandStore>>,
    /// Resolves a stage's SaaS role+action prompt (installed by the host).
    pub(crate) role_prompts: Mutex<Option<crate::role_prompts::RolePromptSource>>,
    kicker: Mutex<Option<Kicker>>,
    peer_waker: Mutex<Option<PeerWaker>>,
    pub(crate) cloud: std::sync::OnceLock<Arc<dyn CloudPlanner>>,
    /// Runs a woken project's Tamma (installed by the host; `None` = wakes wait for recovery).
    pub(crate) waker: Mutex<Option<crate::watch::Waker>>,
    /// The issue sources behind `issue.*` and alert watchers (installed by the host).
    pub(crate) issues: Mutex<Option<Arc<crate::issue_sources::IssueSources>>>,
    pub(crate) limits: Mutex<Option<Arc<dyn crate::tools::LimitsSource>>>,
    pub(crate) peer_transport: Mutex<Arc<dyn crate::orc::peer::PeerTransport>>,
    /// The Brain's `desktop-requirements` backend (installed by the host when signed in).
    pub(crate) requirements_brain: Mutex<Option<Arc<dyn crate::requirements::RequirementsBackend>>>,
    /// Requirements runs whose server-side cancel is being sent right now → "asked again
    /// meanwhile". An overlapping resume or a newer token marks the run instead of sending the
    /// same cancel twice; the sender goes round again with the token stored then.
    pub(crate) requirements_cancels_in_flight: Mutex<HashMap<String, bool>>,
    /// The Brain's `desktop-debug` and `desktop-coding` backends (installed when signed in).
    pub(crate) dev_brain: Mutex<Vec<Arc<dyn crate::devruns::DevBackend>>>,
    /// This computer's device id, for answers given here (installed by the host).
    local_device: Mutex<Option<tamma_core::origin::LocalDeviceId>>,
    /// Debug and coding runs whose server-side cancel is being sent right now → "asked again
    /// meanwhile" (see `requirements_cancels_in_flight`).
    pub(crate) devrun_cancels_in_flight: Mutex<HashMap<String, bool>>,
    /// Workflows currently executing `workflow.cancel` teardown (stopping local turns, cancelling
    /// cloud runs, and removing temp/worktree state). Replayed cancels check this so they never
    /// delete a run's temp dir while the first cancel is still stopping local turns.
    pub(crate) workflow_cancels_in_flight: Mutex<std::collections::HashSet<String>>,
    /// Deferred run cleanups keyed by an active driver id (`driving` key): `(workflow_id, full_cancel)`.
    /// When a cancel cannot clean up yet because a local driver/turn is still exiting, that driver
    /// runs the full `cancel_cleanup` (design snapshot, temp, and worktree removal) — or temp-only
    /// cleanup when `full_cancel == false` — immediately upon releasing its slot.
    pub(crate) deferred_cleanups: Mutex<HashMap<String, Vec<(String, bool)>>>,
}

impl std::fmt::Debug for Workflows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workflows")
            .field("dir", &self.cfg.dir)
            .finish_non_exhaustive()
    }
}

impl Workflows {
    /// Opens the database (WAL recovery + migrations) without running recovery.
    pub fn open(cfg: WorkflowsConfig, sink: EventSink) -> Result<Self> {
        std::fs::create_dir_all(&cfg.dir)
            .map_err(|e| WorkflowError::internal(format!("creating workflow dir: {e}")))?;
        let now = rfc3339_ms(cfg.clock.now_ms());
        let conn = crate::db::open(&cfg.dir.join("workflows.sqlite"), &now)?;
        crate::orc::begin_boot(&conn)?;
        let svc = Workflows {
            conn: Mutex::new(conn),
            sink,
            flush_lock: Mutex::new(()),
            cfg,
            driving: Mutex::new(HashMap::new()),
            drive_done: Condvar::new(),
            devrun_wake_on_exit: Mutex::new(HashMap::new()),
            dev_briefs: Mutex::new(HashMap::new()),
            live_evidence: Mutex::new(Vec::new()),
            live_children: Mutex::new(HashMap::new()),
            caller_test_command_confirmed: std::sync::atomic::AtomicBool::new(false),
            project_config: Mutex::new(None),
            test_command_store: Mutex::new(None),
            role_prompts: Mutex::new(None),
            project_folder: Mutex::new(None),
            registered_project: Mutex::new(None),
            project_repos: Mutex::new(None),
            project_host: Mutex::new(None),
            kicker: Mutex::new(None),
            peer_waker: Mutex::new(None),
            cloud: Default::default(),
            waker: Mutex::new(None),
            issues: Mutex::new(None),
            limits: Mutex::new(None),
            peer_transport: Mutex::new(Arc::new(
                crate::orc::peer::LocalOnlyPeerTransport::default(),
            )),
            requirements_brain: Mutex::new(None),
            requirements_cancels_in_flight: Mutex::new(HashMap::new()),
            dev_brain: Mutex::new(Vec::new()),
            local_device: Mutex::new(None),
            devrun_cancels_in_flight: Mutex::new(HashMap::new()),
            workflow_cancels_in_flight: Mutex::new(std::collections::HashSet::new()),
            deferred_cleanups: Mutex::new(HashMap::new()),
        };
        svc.reconcile_terminal_temp_dirs();
        Ok(svc)
    }

    /// Installs how to read this computer's device id, recorded with answers given here.
    pub fn set_local_device(&self, local: tamma_core::origin::LocalDeviceId) {
        *lock(&self.local_device) = Some(local);
    }

    /// The device an action by `principal` came from (see [`tamma_core::origin::device_of`]).
    pub(crate) fn device_of(&self, principal: &str) -> Option<String> {
        let local = lock(&self.local_device).clone();
        tamma_core::origin::device_of(principal, local.as_ref())
    }

    pub fn set_peer_transport(&self, transport: Arc<dyn crate::orc::peer::PeerTransport>) {
        *lock(&self.peer_transport) = transport;
    }

    pub(crate) fn peer_transport(&self) -> Arc<dyn crate::orc::peer::PeerTransport> {
        lock(&self.peer_transport).clone()
    }

    /// Installs the background peer waker so `wake: true` does not block approval or ingest RPCs.
    pub fn set_peer_waker(&self, waker: PeerWaker) {
        *lock(&self.peer_waker) = Some(waker);
    }

    /// Requests a background peer wake; returns `false` if no host waker is installed.
    pub(crate) fn wake_peer(&self, project_id: &str, message_id: &str) -> bool {
        let waker = lock(&self.peer_waker).clone();
        if let Some(w) = waker {
            w(project_id.to_owned(), message_id.to_owned());
            true
        } else {
            false
        }
    }

    pub fn set_cloud_planner(&self, planner: Arc<dyn CloudPlanner>) {
        let _ = self.cloud.set(planner);
    }

    pub fn set_project_folder(&self, resolve: ProjectFolder) {
        *lock(&self.project_folder) = Some(resolve);
    }

    /// Resolves only projects the person still has; a removed project answers `None`. Used by
    /// the repository check so a removed project is never scanned again.
    pub fn set_registered_project_folder(&self, resolve: ProjectFolder) {
        *lock(&self.registered_project) = Some(resolve);
    }

    /// Every repository a project tracks: its Tamma may change these and nothing else.
    pub fn set_project_repos(&self, resolve: ProjectRepos) {
        *lock(&self.project_repos) = Some(resolve);
    }

    /// The repositories `project` tracks (its folder when no lookup is installed).
    pub(crate) fn project_repos(&self, project: &str) -> Result<Vec<PathBuf>> {
        let lookup = lock(&self.project_repos).clone();
        let mut repos = match lookup {
            Some(lookup) => lookup(project)?,
            None => Vec::new(),
        };
        if repos.is_empty() {
            repos.extend(self.known_project_folder(project)?);
        }
        Ok(repos)
    }

    pub fn set_project_config(&self, resolve: ProjectConfig) {
        *lock(&self.project_config) = Some(resolve);
    }

    /// Where stages read their SaaS role+action prompts (the config catalog's layers).
    pub fn set_role_prompts(&self, source: crate::role_prompts::RolePromptSource) {
        *lock(&self.role_prompts) = Some(source);
    }

    /// The rendered role+action prompt for a stage, or `None` when the stage has no entry in
    /// the stage map or no source is installed. A source that cannot resolve the entry fails
    /// the step loudly.
    pub(crate) fn stage_role_prompt(
        &self,
        repo: Option<&std::path::Path>,
        stage_id: &str,
        bug: bool,
    ) -> Result<Option<String>> {
        let Some(entry) = crate::role_prompts::stage_prompt(stage_id, bug) else {
            return Ok(None);
        };
        let Some(source) = lock(&self.role_prompts).clone() else {
            return Ok(None);
        };
        source(repo, entry.role, entry.action).map(Some)
    }

    /// Where Tamma's `providers.limits` tool reads account limits.
    pub fn set_limits_source(&self, source: Arc<dyn crate::tools::LimitsSource>) {
        *lock(&self.limits) = Some(source);
    }

    pub(crate) fn limits_source(&self) -> Arc<dyn crate::tools::LimitsSource> {
        if let Some(source) = lock(&self.limits).clone() {
            return source;
        }
        match self.cfg.ports.hub.clone() {
            Some(hub) => hub,
            None => Arc::new(crate::tools::NoLimits),
        }
    }

    /// Installs the issue sources behind the `issue.*` tools and alert watchers.
    pub fn set_issue_sources(&self, sources: crate::issue_sources::IssueSources) {
        *lock(&self.issues) = Some(Arc::new(sources));
    }

    /// Installs one backend for GitHub and Linear (see
    /// [`crate::issue_sources::IssueSources::single`]).
    pub fn set_issue_tracker(&self, tracker: Arc<dyn crate::issues::IssueTracker>) {
        self.set_issue_sources(crate::issue_sources::IssueSources::single(tracker));
    }

    /// The installed issue sources; with none, every call explains how to connect a tracker.
    pub(crate) fn issue_sources(&self) -> Arc<crate::issue_sources::IssueSources> {
        lock(&self.issues).clone().unwrap_or_default()
    }

    /// Installs the background driver used by non-waiting starts, responses and schedules.
    pub fn set_kicker(&self, kicker: Kicker) {
        *lock(&self.kicker) = Some(kicker);
    }

    /// Test harnesses only: on this engine (which has no test command card to ask the person
    /// on), a test command passed to `workflow.start` counts as the person's confirmed one.
    #[cfg(feature = "test-fixtures")]
    pub fn confirm_caller_test_commands_for_tests(&self) {
        self.caller_test_command_confirmed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a test command passed to `workflow.start` is confirmed by being passed: only on
    /// a test harness that said so, and never where a test command card can ask the person.
    pub(crate) fn caller_test_command_confirmed(&self) -> bool {
        !self.has_test_command_store()
            && self
                .caller_test_command_confirmed
                .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn has_kicker(&self) -> bool {
        lock(&self.kicker).is_some()
    }

    /// Requests a background drive (no-op without a kicker: callers then drive inline).
    pub(crate) fn kick(&self, workflow_id: &str) {
        let kicker = lock(&self.kicker).clone();
        if let Some(k) = kicker {
            k(workflow_id.to_owned());
        }
    }

    pub fn config(&self) -> &WorkflowsConfig {
        &self.cfg
    }

    pub fn faults(&self) -> &Arc<Faults> {
        &self.cfg.faults
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.cfg.clock.now_ms()
    }

    /// UTC RFC 3339 millisecond timestamp from the injectable clock.
    pub(crate) fn now(&self) -> String {
        rfc3339_ms(self.now_ms())
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction, then drains the outbox.
    pub(crate) fn tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let out = {
            let mut conn = lock(&self.conn);
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            tx.commit()?;
            out
        };
        self.flush();
        Ok(out)
    }

    /// Runs a read-only closure against the connection.
    /// Number of active executions for the desktop quit decision.
    pub fn running_workflow_count(&self) -> Result<u64> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM workflows WHERE status = 'running'",
                [],
                |row| row.get(0),
            )?)
        })
    }

    /// Read-only link between a worktree's `workflow_id` and its workflow run, project, and any
    /// already-recorded pull request (no network calls).
    pub fn worktree_link(&self, workflow_id: &str) -> Result<Option<WorktreeWorkflowLink>> {
        self.read(|c| {
            let row: Option<(String, String, String)> = c
                .query_row(
                    "SELECT workflow_id, project_id, outputs FROM workflows WHERE workflow_id = ?1",
                    [workflow_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(row.map(|(run_id, project_id, outputs_raw)| {
                let outputs: Value = serde_json::from_str(&outputs_raw).unwrap_or(Value::Null);
                let (pr_number, pr_url) = extract_recorded_pr(&outputs);
                WorktreeWorkflowLink {
                    run_id,
                    project_id: (!project_id.is_empty()).then_some(project_id),
                    pr_number,
                    pr_url,
                }
            }))
        })
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = lock(&self.conn);
        f(&conn)
    }

    /// Delivers committed outbox events to the sink in commit order. Returns how many were
    /// delivered; stops at the first sink failure (retried on the next flush).
    pub fn flush(&self) -> usize {
        let _guard = lock(&self.flush_lock);
        let mut delivered = 0;
        loop {
            let batch = match self.read(|c| events::pending(c, 64)) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(error = %e, "reading the workflow outbox failed");
                    return delivered;
                }
            };
            if batch.is_empty() {
                return delivered;
            }
            for (id, event) in batch {
                if let Err(e) = (self.sink)(&event) {
                    tracing::warn!(error = %e, event_type = %event.event_type, "event sink rejected an outbox event; will retry");
                    return delivered;
                }
                if let Err(e) = self.read(|c| events::mark_delivered(c, id)) {
                    tracing::warn!(error = %e, "marking an outbox event delivered failed");
                    return delivered;
                }
                delivered += 1;
            }
        }
    }

    /// Undelivered outbox depth (diagnostics).
    pub fn outbox_pending(&self) -> Result<usize> {
        self.read(|c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM outbox WHERE delivered_at IS NULL",
                [],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(n).unwrap_or(0))
        })
    }

    /// Records `TAMMA_AI.RUN.ENGINE` once for a Tamma AI run: `{runId, workflowId, engine,
    /// requested}`, where `engine` (`lite` or `full`) is the engine the run started on and
    /// `requested` the one the seat's tier and choice asked for. Ids and engine names only: no
    /// paths, emails or tokens. A second call for the same run (a replayed start) records
    /// nothing.
    pub fn record_tamma_ai_engine(
        &self,
        run_id: &str,
        workflow_id: &str,
        engine: &str,
        requested: &str,
    ) -> Result<bool> {
        let id_like = |v: &str| {
            !v.is_empty()
                && v.len() <= 128
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        };
        let engine_like = |v: &str| matches!(v, "lite" | "full");
        if !id_like(run_id)
            || !id_like(workflow_id)
            || !engine_like(engine)
            || !engine_like(requested)
        {
            return Err(WorkflowError::invalid("not a Tamma AI run engine record"));
        }
        self.tx(|tx| {
            let seen: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE event_type = ?1
                    AND json_extract(payload, '$.runId') = ?2)",
                params![TAMMA_AI_RUN_ENGINE, run_id],
                |r| r.get(0),
            )?;
            if seen {
                return Ok(false);
            }
            events::ev(
                TAMMA_AI_RUN_ENGINE,
                serde_json::json!({
                    "runId": run_id,
                    "workflowId": workflow_id,
                    "engine": engine,
                    "requested": requested,
                }),
            )
            .tag("runId", run_id)
            .emit(tx)?;
            Ok(true)
        })
    }

    /// Restart recovery: re-delivers the outbox, boots the resident orchestrator, marks
    /// interrupted schedule claims `unknown`, redelivers pending acceptance requests and drives
    /// workflows that were mid-stage when the daemon stopped.
    pub fn recover(&self) -> Result<Value> {
        crate::design_snapshot::sweep(&self.cfg.dir);
        self.flush();
        let orc = self.orc_boot()?;
        let unknown = self.schedule_recover()?;
        let rerouted = self.redeliver_acceptance()?;
        let help_answered = self.recover_help_answers()?;
        let wakes = self.watch_recover()?;
        let mut resumed = Vec::new();
        let requirements = if self.cfg.resume_on_recover {
            match self.requirements_resume(serde_json::json!({})) {
                Ok(v) => v["runs"].as_array().map_or(0, Vec::len),
                Err(e) => {
                    tracing::warn!(error = %e, "requirements resume failed");
                    0
                }
            }
        } else {
            0
        };
        let devruns = if self.cfg.resume_on_recover {
            match self.devruns_resume(serde_json::json!({})) {
                Ok(v) => v["runs"].as_array().map_or(0, Vec::len),
                Err(e) => {
                    tracing::warn!(error = %e, "devruns resume failed");
                    0
                }
            }
        } else {
            0
        };
        if self.cfg.resume_on_recover {
            for wf in self.running_workflows()? {
                match self.drive(&wf) {
                    Ok(status) => {
                        resumed.push(serde_json::json!({"workflow_id": wf, "status": status}))
                    }
                    Err(e) => {
                        tracing::warn!(workflow_id = %wf, error = %e, "workflow resume failed");
                        resumed.push(serde_json::json!({"workflow_id": wf, "error": e.message}));
                    }
                }
            }
        }
        Ok(serde_json::json!({
            "orc": orc,
            "schedule_unknown": unknown,
            "acceptance_redelivered": rerouted,
            "help_answered": help_answered,
            "wakes_redelivered": wakes,
            "resumed": resumed,
            "requirements_open": requirements,
            "devruns_open": devruns,
        }))
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn rfc3339_ms(ms: i64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let fmt = time::macros::format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
    );
    t.format(&fmt)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into())
}

/// Idempotency receipt lookup: same `(scope, command_id)` + same digest replays the stored
/// response; a different digest is an ID-reuse error.
pub(crate) fn receipt_lookup(
    tx: &Connection,
    scope: &str,
    command_id: &str,
    params_value: &Value,
) -> Result<(String, Option<Value>)> {
    let digest = RequestDigest::compute(scope, params_value)
        .as_str()
        .to_owned();
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT digest, response FROM receipts WHERE scope = ?1 AND command_id = ?2",
            params![scope, command_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((d, _)) if d != digest => Err(WorkflowError::new(
            ErrorCode::CommandIdReuse,
            format!("command_id {command_id} was already used with different parameters"),
        )),
        Some((_, response)) => Ok((digest, Some(serde_json::from_str(&response)?))),
        None => Ok((digest, None)),
    }
}

pub(crate) fn receipt_store(
    tx: &Connection,
    scope: &str,
    command_id: &str,
    digest: &str,
    response: &Value,
) -> Result<()> {
    tx.execute(
        "INSERT INTO receipts (scope, command_id, digest, response, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            scope,
            command_id,
            digest,
            serde_json::to_string(response)?,
            tamma_core::now_rfc3339()
        ],
    )?;
    Ok(())
}

/// A fresh UUIDv7 string.
pub(crate) fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Bounds and validates a client-supplied identifier (`StableId` grammar).
pub(crate) fn stable_id(field: &str, v: &str) -> Result<()> {
    if crate::documents::schemas::is_stable_id(v) {
        Ok(())
    } else {
        Err(WorkflowError::invalid(format!(
            "`{field}` must be a stable identifier ([A-Za-z0-9][A-Za-z0-9._:-]{{0,127}})"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_contract_utc() {
        let s = rfc3339_ms(1_764_324_000_123);
        assert!(s.ends_with('Z') && s.contains(".123"), "{s}");
        assert!(crate::documents::shape::is_utc_timestamp(&s));
    }

    #[test]
    fn faults_fire_exactly_n_times() {
        let f = Faults::default();
        f.arm("x", 1);
        assert!(f.hit("x").is_err());
        assert!(f.hit("x").is_ok());
        assert!(f.hit("y").is_ok());
    }
}
