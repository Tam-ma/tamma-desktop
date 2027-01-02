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
    /// How long the check before merge waits for the asked-items read that review
    /// started on the same change, before it stops that read and starts its own.
    pub early_read_wait: Duration,
    /// Optional user-configured maximum concurrent top-level sub-threads per project.
    /// `None` derives the default from hardware capacity (`available_parallelism()`,
    /// floored at [`crate::orc::subthreads::MIN_DEFAULT_SUBTHREAD_CONCURRENCY`]) per Lawh D-9.
    pub max_concurrent_subthreads: Option<usize>,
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
            early_read_wait: Duration::from_secs(120),
            max_concurrent_subthreads: None,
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
    "workflow.auto_continue.before_resume",
    "workflow.auto_continue.resume",
    "workflow.failed.remove",
    "orc.queue.settle",
    "orc.tool.before_record",
    "flows.held_start",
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

/// Called with the prompts each time [`Workflows::set_store_prompts`] replaces the cache.
pub type StorePromptsHook = Arc<dyn Fn(crate::flow_store::LoadedPrompts) + Send + Sync>;

/// Construction parameters.
#[derive(Debug, Clone)]
pub struct WorkflowsConfig {
    /// `TAMMA_HOME/workflows`.
    pub dir: PathBuf,
    /// `TAMMA_HOME` when opened from a daemon state root.
    pub state_root: Option<PathBuf>,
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
    /// Automatically collapse small `adl.issue-to-pr` tasks onto the single-brief fast path.
    /// Enabled by default in production (`WorkflowsConfig::new` / `for_state_root`).
    pub fast_path: bool,
    /// This computer's secret and identity HMACs for the curl/wget secret scan (set by
    /// `tammad` from the keychain; `None` in tests and without a keychain).
    pub net_digests: Option<Arc<tamma_decide::netscan::Digests>>,
}

impl WorkflowsConfig {
    pub fn new(dir: PathBuf, agent_pids: tamma_core::agent_pids::AgentPidRegistry) -> Self {
        WorkflowsConfig {
            dir,
            state_root: None,
            ports: Ports::with_agent_pids(agent_pids),
            clock: Arc::new(SystemClock),
            faults: Faults::new(),
            limits: Limits::default(),
            resume_on_recover: true,
            requirements: crate::requirements::RequirementsConfig::default(),
            devruns: crate::devruns::DevRunsConfig::default(),
            fast_path: true,
            net_digests: None,
        }
    }

    pub fn for_state_root(
        root: &tamma_core::StateRoot,
        agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    ) -> Self {
        let mut cfg = Self::new(root.path().join("workflows"), agent_pids);
        cfg.state_root = Some(root.path().to_path_buf());
        cfg
    }
}

/// Asks the host to drive a workflow in the background (the daemon spawns a blocking task).
pub type ProjectFolder = Arc<dyn Fn(&str) -> Result<Option<PathBuf>> + Send + Sync>;
/// Every repository folder a project tracks.
pub type ProjectRepos = Arc<dyn Fn(&str) -> Result<Vec<PathBuf>> + Send + Sync>;
pub type ProjectConfig = Arc<dyn Fn(&std::path::Path) -> Result<Value> + Send + Sync>;

pub type Kicker = Arc<dyn Fn(String) + Send + Sync>;
/// Asks the host to wake a workflow or devrun after `delay_ms` milliseconds.
pub type DelayedKicker = Arc<dyn Fn(String, u64) + Send + Sync>;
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

/// One remote playbook advertised by the Tamma AI catalog.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CloudCatalogEntry {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_version: Option<String>,
    pub tier: String,
    pub delivers_changes: bool,
    #[serde(default)]
    pub roles: Vec<String>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// Result of loading the remote playbook catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudCatalogResult {
    /// Fresh or cached catalog entries.
    Loaded(Vec<CloudCatalogEntry>),
    /// No catalog is available from the server and none is cached locally.
    Unavailable,
}

/// Outcome of starting a remote Brain run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudStart {
    pub run_id: String,
    /// Pinned workflow version's `delivers_changes` from `StartRunResponse` (`None` on older
    /// gateways, where clients fail safe to `true`).
    pub delivers_changes: Option<bool>,
}

/// Remote playbook execution through the host. Only the explicitly submitted request
/// crosses the service boundary. The repository path stays with the local executor.
pub trait CloudPlanner: Send + Sync {
    fn enabled(&self) -> Result<bool>;
    fn validate_request(&self, request: &str) -> Result<()>;
    fn start(&self, workflow: &crate::engine::WorkflowRow, playbook: &str) -> Result<String>;
    /// Starts a remote playbook and returns its run id plus the pinned `delivers_changes` flag
    /// from the start response when present.
    fn start_run(
        &self,
        workflow: &crate::engine::WorkflowRow,
        playbook: &str,
    ) -> Result<CloudStart> {
        Ok(CloudStart {
            run_id: self.start(workflow, playbook)?,
            delivers_changes: None,
        })
    }
    /// Loads the remote playbook catalog (fresh, or cached fallback on transient error).
    fn catalog(&self) -> Result<CloudCatalogResult> {
        Ok(CloudCatalogResult::Unavailable)
    }
    /// Reads the locally cached playbook catalog without contacting the server.
    fn cached_catalog(&self) -> Result<Option<Vec<CloudCatalogEntry>>> {
        Ok(None)
    }
    fn status(&self, run_id: &str) -> Result<String>;
    fn cancel(&self, run_id: &str) -> Result<()>;
    /// Checks whether `run_id` still exists on the remote cell or has expired/been purged.
    fn cell_run_presence(&self, _run_id: &str) -> Result<CellRunPresence> {
        Ok(CellRunPresence::Unknown)
    }
}

/// What a cancelled debug or coding run wakes: (the work run, the coding run of a hand-off).
pub(crate) type WakeTargets = (Option<String>, Option<String>);

/// The database and its ordered outbox share a lifetime, including for background writes.
pub(crate) struct WorkflowStore {
    conn: Mutex<Connection>,
    /// Dedicated read-only WAL connection so bounded durable recovery and read-only policy checks
    /// never block on `conn` while a committing worker holds the write mutex.
    read_conn: Mutex<Connection>,
    /// The bounded reads' own read-only connection. A bounded read that runs out of time
    /// interrupts this one only, never a read on `read_conn` (such as the live dial).
    bounded_conn: Mutex<Connection>,
    /// Interrupt handle for `bounded_conn` so a timed-out bounded read cancels its in-flight
    /// SQLite query promptly after the caller's deadline expires.
    bounded_interrupt: rusqlite::InterruptHandle,
    sink: EventSink,
    flush_lock: Mutex<()>,
    /// Coalescing flags for off-path background outbox flushing (used on the approval commit path
    /// so a slow/blocked event sink can never stall returning a committed decision to the caller).
    flush_requested: std::sync::atomic::AtomicBool,
    flush_active: std::sync::atomic::AtomicBool,
    /// Test-only (`test-fixtures`): optional delay injected around `tx.commit()` while holding
    /// `conn` to deterministically test slow SQLite commits and bounded recovery.
    #[cfg(feature = "test-fixtures")]
    commit_delay_for_tests: Mutex<std::collections::VecDeque<Duration>>,
    /// Test-only (`test-fixtures`): how many commits through
    /// [`WorkflowStore::tx_commit_or_rollback_no_flush`] waited for the disk (`durable`).
    #[cfg(feature = "test-fixtures")]
    durable_commits_for_tests: std::sync::atomic::AtomicU64,
    /// Held tool calls the rules allowed: answered first, recorded after (`held_record`).
    pub(crate) held: crate::held_record::HeldRecorder,
}

/// Outcome of a transaction body that can explicitly roll back without treating rollback as a
/// database error (e.g. a held call claimed elsewhere while its rules transaction ran).
pub(crate) enum TxOutcome<T, R> {
    Commit(T),
    Rollback(R),
}

/// A checkout removal that must wait for the last reader to exit.
pub(crate) type CheckoutCleanup = Box<dyn FnOnce(&Workflows) + Send>;

/// The workflow runtime. A background driver holds the same runtime until its exit
/// hooks have run, even when the foreground drive has already returned.
#[derive(Clone, Debug)]
pub struct Workflows(Arc<WorkflowState>);

impl std::ops::Deref for Workflows {
    type Target = WorkflowState;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// One registered in-process waiter for a `repo_confirm` card:
/// `(token, optional deadline, claimed_by_answer)`.
pub(crate) type RepoConfirmWaiterEntry = (u64, Option<std::time::Instant>, bool);

#[doc(hidden)]
pub struct WorkflowState {
    store: Arc<WorkflowStore>,
    pub(crate) cfg: WorkflowsConfig,
    /// Workflows being driven → "another drive was requested meanwhile".
    pub(crate) driving: Mutex<HashMap<String, bool>>,
    /// Signalled whenever a driver releases its claim (synchronous callers wait on it).
    pub(crate) drive_done: Condvar,
    /// Set unconditionally by [`Workflows::close_load_gate`] on daemon shutdown so
    /// [`Workflows::unless_shutting_down`] trips even when no machine-load gate is configured.
    pub(crate) shutting_down: std::sync::atomic::AtomicBool,
    /// Cancelled debug and coding runs whose waiter wakes once the run's driver stops: the
    /// driver's run id → (the work run, the coding run) to wake. Changed only under `driving`.
    pub(crate) devrun_wake_on_exit: Mutex<HashMap<String, WakeTargets>>,
    /// The step briefs of debug and coding runs on Tamma AI, by run id: RAM only (a server
    /// directive's brief is never stored); after a restart the local policy's brief stands in.
    pub(crate) dev_briefs: Mutex<HashMap<String, String>>,
    /// The Brain step's original raw role per debug/coding run id (RAM only, like the brief).
    pub(crate) dev_brain_roles: Mutex<HashMap<String, String>>,
    /// The Brain step's original raw role per requirements run id (RAM only).
    pub(crate) req_brain_roles: Mutex<HashMap<String, String>>,
    /// A `file_issue` step's call per run (memory only, like the brief).
    pub(crate) dev_file_issues: Mutex<HashMap<String, crate::deferred_issue::DeferredIssue>>,
    /// What Tamma AI steps measured, for the runs' evidence folders: RAM only.
    pub(crate) live_evidence: crate::evidence::LiveEvidence,
    /// Per-waiter `(token, deadline)` registrations for in-process `brain.run.start` waiters
    /// on `repo_confirm` cards (RAM only; cleared on restart or when a waiter exits/expires).
    pub(crate) live_repo_confirm_waiters: Mutex<HashMap<String, Vec<RepoConfirmWaiterEntry>>>,
    /// Monotonic token generator for `live_repo_confirm_waiters`.
    pub(crate) next_repo_confirm_waiter_token: std::sync::atomic::AtomicU64,
    /// Number of live callers waiting on each open `unconfined_check` bookmark so cancelling one
    /// child only retires the card once no other child is still waiting on it.
    pub(crate) unconfined_check_waiters: Mutex<HashMap<String, usize>>,
    /// RAM-only map from `project_id` to the project folder observed at `repo_confirm_stage`,
    /// used to re-validate the live git `origin` push URL when the card is answered (never
    /// persisted or emitted in events).
    pub(crate) repo_confirm_paths: Mutex<HashMap<String, PathBuf>>,
    /// One optional read per run, shared by diff review and the premerge decision.
    pub(crate) review_asks: Mutex<HashMap<String, Arc<crate::completion::ReviewAsk>>>,
    /// Failed or merged checkout removals, keyed by the reader's driver id under `driving`.
    pub(crate) checkout_cleanups: Mutex<HashMap<String, Vec<CheckoutCleanup>>>,
    /// Issue-cycle coding children this process is driving, by `work id \n work stage` → a
    /// stop was asked. A child row that is not here after a restart is an orphan (its parent
    /// on Tamma AI was interrupted) and `devruns.resume` ends it.
    pub(crate) live_children: Mutex<HashMap<String, bool>>,
    /// Active runs waiting for an app update that this process already tried once on resume
    /// (`requirements_resume` / `devruns_resume`); explicit Continue always retries.
    pub(crate) update_wait_tried: Mutex<std::collections::HashSet<String>>,
    /// Test harnesses only (`test-fixtures`): a caller's test command counts as the person's
    /// own on an engine with no test command card. Never set in the daemon or Desktop.
    caller_test_command_confirmed: std::sync::atomic::AtomicBool,
    /// Test harnesses only: actions the policy denies outright, so a test can reach a branch
    /// the shipped levels never take. Not in a shipped build.
    #[cfg(feature = "test-fixtures")]
    pub(crate) blocked_actions_for_tests: Mutex<std::collections::HashSet<String>>,
    /// Test harnesses only: actions whose gate asks the person whatever the policy says. Not
    /// in a shipped build.
    #[cfg(feature = "test-fixtures")]
    asked_actions_for_tests: Mutex<std::collections::HashSet<String>>,
    /// Test harnesses only: what starts a stop run's driver ([`crate::processes::StopSpawner`]).
    #[cfg(feature = "test-fixtures")]
    pub(crate) stop_spawner_for_tests: Mutex<Option<crate::processes::StopSpawner>>,
    pub(crate) project_folder: Mutex<Option<ProjectFolder>>,
    /// The folder of a project that is still registered (no fallback to past runs).
    pub(crate) registered_project: Mutex<Option<ProjectFolder>>,
    pub(crate) project_repos: Mutex<Option<ProjectRepos>>,
    /// Who a running provider turn is for (the daemon's turn registry).
    pub(crate) turn_owners: Mutex<Option<crate::machine::TurnOwners>>,
    /// The project repository list the `repos.record` step writes to (installed by the host).
    pub(crate) repo_registry: Mutex<Option<Arc<dyn crate::shared_flows::RepoRegistry>>>,
    /// Whether a thread goes on (the thread runtime's), for a recorded program whose run ended.
    pub(crate) thread_states: Mutex<Option<Arc<dyn crate::processes::ThreadStates>>>,
    /// The OS calls the process stop primitives make (the OS itself unless a test sets one).
    pub(crate) process_control: Mutex<Option<Arc<dyn crate::processes::ProcessControl>>>,
    /// The gate before heavy steps; off until the host turns it on.
    pub(crate) load_gate: Mutex<Option<Arc<crate::machine::LoadGate>>>,
    /// Held while a shared flow's start checks for a run and starts one: two triggers at once
    /// start one run.
    pub(crate) shared_flow_starts: Mutex<()>,
    /// `run-ended` triggers a stop run already going answered: its end starts one follow-up.
    pub(crate) stop_reruns: Mutex<crate::processes::StopReruns>,
    /// Tamma started and what ended runs left has not been stopped yet: the stop flow was not
    /// there. It goes when the host provides that flow ([`Self::set_shared_flows`]).
    pub(crate) left_processes_due: std::sync::atomic::AtomicBool,
    /// This open's id, on every process it records: at start, a record another instance made is
    /// a leftover whatever its run's row says.
    pub(crate) instance_id: String,
    /// Projects whose start sweep goes on ([`Self::stop_left_processes_at_start`]).
    pub(crate) start_sweeps: Mutex<std::collections::BTreeSet<String>>,
    /// The shared flow definitions the host provided ([`Self::set_shared_flows`]): none until
    /// it does, and the app ships none of its own.
    pub(crate) shared_flows: Mutex<Arc<crate::shared_flows::Loaded>>,
    /// Verified prompts loaded from the R2 flow/prompt store ([`Self::set_store_prompts`]).
    pub(crate) store_prompts: Mutex<Arc<crate::flow_store::LoadedPrompts>>,
    /// Listener notified whenever [`Self::set_store_prompts`] updates the R2 prompt cache.
    pub(crate) store_prompts_hook: Mutex<Option<StorePromptsHook>>,
    /// The shared flows (id, version) already reported off by this process: said once each.
    pub(crate) shared_flows_reported_off:
        Mutex<std::collections::BTreeSet<(String, Option<String>)>>,
    /// Projects and threads for the hand-off tools (installed by the host).
    pub(crate) project_host: Mutex<Option<Arc<dyn crate::handoff::ProjectHost>>>,
    pub(crate) project_config: Mutex<Option<ProjectConfig>>,
    /// Records the person's answer to the test command question (installed by the host).
    pub(crate) test_command_store: Mutex<Option<crate::test_command::TestCommandStore>>,
    /// Resolves a stage's SaaS role+action prompt (installed by the host).
    pub(crate) role_prompts: Mutex<Option<crate::role_prompts::RolePromptSource>>,
    /// Runs and store flow starts waiting for the prompt store ([`crate::prompt_wait`]).
    pub(crate) prompt_waits: crate::prompt_wait::PromptWaits,
    kicker: Mutex<Option<Kicker>>,
    delayed_kicker: Mutex<Option<DelayedKicker>>,
    peer_waker: Mutex<Option<PeerWaker>>,
    pub(crate) cloud: std::sync::OnceLock<Arc<dyn CloudPlanner>>,
    /// Runs a woken project's Tamma (installed by the host; `None` = wakes wait for recovery).
    pub(crate) waker: Mutex<Option<crate::watch::Waker>>,
    /// Orchestrator wake-ups for asks held for it ([`crate::orc::asks`]), recorded inside a
    /// transaction and dispatched once it commits.
    pub(crate) ask_wakes: Mutex<Vec<(String, String)>>,
    /// The works a failed run's wake-up reads about now ([`crate::orc::person_first`]).
    pub(crate) wakes_reading: crate::orc::person_first::Works,
    /// Runs the Orchestrator's background threads (installed by the host; `None` = a side task
    /// runs inside the turn that asked for it).
    pub(crate) side_quest_runner: Mutex<Option<crate::orc::subthreads::SideQuestRunner>>,
    /// Optional user-configured concurrency limit for live sub-threads per project (`None` =
    /// hardware-derived default via `default_subthread_concurrency()`).
    pub(crate) max_concurrent_subthreads: Mutex<Option<usize>>,
    /// Reads a project's chat queue off the request path (installed by the host; `None` = the
    /// call that filled the queue reads it).
    pub(crate) chat_queue_runner: Mutex<Option<crate::orc::queue::ChatQueueRunner>>,
    /// Projects whose chat queue is being read now → "more came meanwhile".
    pub(crate) chat_queue_draining: crate::orc::queue::Draining,
    /// Whether the host is stopping (installed by the host): then no message is picked up.
    pub(crate) chat_queue_stopping: Mutex<Option<crate::orc::queue::ChatQueueStopping>>,
    /// The issue sources behind `issue.*` and alert watchers (installed by the host).
    pub(crate) issues: Mutex<Option<Arc<crate::issue_sources::IssueSources>>>,
    pub(crate) limits: Mutex<Option<Arc<dyn crate::tools::LimitsSource>>>,
    thread_switch: Mutex<Option<Arc<dyn crate::tools::ThreadSwitchSource>>>,
    /// The Juice connector behind the designer's tools (installed by the host).
    pub(crate) design: Mutex<Option<Arc<tamma_connectors::juice::Juice>>>,
    /// Workflow id → the question its design step must ask before it goes on: one of its
    /// Juice calls ended in something only the person can clear.
    pub(crate) design_stops: Mutex<HashMap<String, crate::design_tools::DesignStop>>,
    /// Held across a design's budget check, the Juice call and its spend record, so two
    /// designs at once cannot both fit in the last of a budget.
    pub(crate) design_spend: Mutex<()>,
    /// Spend ids of the creates live in this process, from the reserve to their own settle:
    /// start-up recovery leaves these rows to the create that owns them.
    pub(crate) design_in_flight: Mutex<std::collections::HashSet<String>>,
    models: Mutex<Option<Arc<dyn crate::tools::ModelsSource>>>,
    pub(crate) thread_history: Mutex<Option<Arc<dyn crate::tools::ThreadHistorySource>>>,
    pub(crate) context_source: Mutex<Option<Arc<dyn crate::tools::ContextSource>>>,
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
    /// Per-devrun cancellation flags for in-flight local test / base-verification commands.
    pub(crate) devrun_test_cancels: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>,
    /// Workflows currently executing `workflow.cancel` teardown (stopping local turns, cancelling
    /// cloud runs, and removing temp/worktree state). Replayed cancels check this so they never
    /// delete a run's temp dir while the first cancel is still stopping local turns.
    pub(crate) workflow_cancels_in_flight: Mutex<std::collections::HashSet<String>>,
    /// Deferred run cleanups keyed by an active driver id (`driving` key): `(workflow_id, full_cancel)`.
    /// When a cancel cannot clean up yet because a local driver/turn is still exiting, that driver
    /// runs the full `cancel_cleanup` (design snapshot, temp, and worktree removal) — or temp-only
    /// cleanup when `full_cancel == false` — immediately upon releasing its slot.
    pub(crate) deferred_cleanups: Mutex<HashMap<String, Vec<(String, bool)>>>,
    /// Daemon-owned `blocks.v1` private values (never supplied by the window).
    pub(crate) blocks_v1_private_values: Mutex<Vec<String>>,
}

impl std::fmt::Debug for WorkflowState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkflowState")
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
        let db_path = cfg.dir.join("workflows.sqlite");
        let conn = crate::db::open(&db_path, &now)?;
        let read_conn = crate::db::open_readonly(&db_path)?;
        let bounded_conn = crate::db::open_readonly(&db_path)?;
        let bounded_interrupt = bounded_conn.get_interrupt_handle();
        crate::orc::begin_boot(&conn)?;
        crate::policy::drop_custom_levels(&conn, &now)?;
        let initial_subthread_cap = cfg.limits.max_concurrent_subthreads.map(|n| n.max(1));
        let svc = Workflows(Arc::new(WorkflowState {
            store: Arc::new(WorkflowStore {
                conn: Mutex::new(conn),
                read_conn: Mutex::new(read_conn),
                bounded_conn: Mutex::new(bounded_conn),
                bounded_interrupt,
                sink,
                flush_lock: Mutex::new(()),
                flush_requested: std::sync::atomic::AtomicBool::new(false),
                flush_active: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "test-fixtures")]
                commit_delay_for_tests: Mutex::new(std::collections::VecDeque::new()),
                #[cfg(feature = "test-fixtures")]
                durable_commits_for_tests: std::sync::atomic::AtomicU64::new(0),
                held: crate::held_record::HeldRecorder::new(&cfg.dir),
            }),
            cfg,
            driving: Mutex::new(HashMap::new()),
            drive_done: Condvar::new(),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
            devrun_wake_on_exit: Mutex::new(HashMap::new()),
            dev_briefs: Mutex::new(HashMap::new()),
            dev_brain_roles: Mutex::new(HashMap::new()),
            req_brain_roles: Mutex::new(HashMap::new()),
            dev_file_issues: Mutex::new(HashMap::new()),
            live_evidence: Mutex::new(Vec::new()),
            live_repo_confirm_waiters: Mutex::new(HashMap::new()),
            next_repo_confirm_waiter_token: std::sync::atomic::AtomicU64::new(1),
            unconfined_check_waiters: Mutex::new(HashMap::new()),
            repo_confirm_paths: Mutex::new(HashMap::new()),
            review_asks: Mutex::new(HashMap::new()),
            checkout_cleanups: Mutex::new(HashMap::new()),
            live_children: Mutex::new(HashMap::new()),
            update_wait_tried: Mutex::new(std::collections::HashSet::new()),
            caller_test_command_confirmed: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            blocked_actions_for_tests: Mutex::new(std::collections::HashSet::new()),
            #[cfg(feature = "test-fixtures")]
            asked_actions_for_tests: Mutex::default(),
            #[cfg(feature = "test-fixtures")]
            stop_spawner_for_tests: Mutex::default(),
            project_config: Mutex::new(None),
            test_command_store: Mutex::new(None),
            role_prompts: Mutex::new(None),
            prompt_waits: Default::default(),
            project_folder: Mutex::new(None),
            registered_project: Mutex::new(None),
            project_repos: Mutex::new(None),
            turn_owners: Mutex::new(None),
            repo_registry: Mutex::new(None),
            thread_states: Mutex::new(None),
            process_control: Mutex::new(None),
            load_gate: Mutex::new(None),
            shared_flow_starts: Mutex::new(()),
            stop_reruns: Mutex::default(),
            left_processes_due: std::sync::atomic::AtomicBool::default(),
            instance_id: uuid::Uuid::new_v4().to_string(),
            start_sweeps: Mutex::default(),
            shared_flows: Mutex::default(),
            store_prompts: Mutex::default(),
            store_prompts_hook: Mutex::new(None),
            shared_flows_reported_off: Mutex::default(),
            project_host: Mutex::new(None),
            kicker: Mutex::new(None),
            delayed_kicker: Mutex::new(None),
            peer_waker: Mutex::new(None),
            cloud: Default::default(),
            waker: Mutex::new(None),
            ask_wakes: Mutex::new(Vec::new()),
            wakes_reading: Mutex::default(),
            side_quest_runner: Mutex::new(None),
            max_concurrent_subthreads: Mutex::new(initial_subthread_cap),
            chat_queue_runner: Mutex::new(None),
            chat_queue_draining: Mutex::new(HashMap::new()),
            chat_queue_stopping: Mutex::new(None),
            issues: Mutex::new(None),
            limits: Mutex::new(None),
            thread_switch: Mutex::new(None),
            design: Mutex::new(None),
            design_stops: Mutex::new(HashMap::new()),
            design_spend: Mutex::new(()),
            design_in_flight: Mutex::new(std::collections::HashSet::new()),
            models: Mutex::new(None),
            thread_history: Mutex::new(None),
            context_source: Mutex::new(None),
            peer_transport: Mutex::new(Arc::new(
                crate::orc::peer::LocalOnlyPeerTransport::default(),
            )),
            requirements_brain: Mutex::new(None),
            requirements_cancels_in_flight: Mutex::new(HashMap::new()),
            dev_brain: Mutex::new(Vec::new()),
            local_device: Mutex::new(None),
            devrun_cancels_in_flight: Mutex::new(HashMap::new()),
            devrun_test_cancels: Mutex::new(HashMap::new()),
            workflow_cancels_in_flight: Mutex::new(std::collections::HashSet::new()),
            deferred_cleanups: Mutex::new(HashMap::new()),
            blocks_v1_private_values: Mutex::new(Vec::new()),
        }));
        svc.reconcile_terminal_temp_dirs();
        // Records of held calls the rules allowed that a stop cut off before the store held
        // them: queued again, and written by the held-record writer (skipped when held).
        if svc.store.held.load() > 0 {
            crate::held_record::HeldRecorder::ensure_writer(&svc.store);
        }
        Ok(svc)
    }

    /// Installs how to read this computer's device id, recorded with answers given here.
    pub fn set_local_device(&self, local: tamma_core::origin::LocalDeviceId) {
        *lock(&self.local_device) = Some(local);
    }

    /// Installs the daemon-owned list of private values used by `blocks.v1` cleaning.
    pub fn set_blocks_v1_private_values(&self, values: Vec<String>) {
        *lock(&self.blocks_v1_private_values) = values;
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

    /// Installs the lookup of who a running provider turn is for: a busy agent process is tied
    /// to its turn's project.
    pub fn set_turn_owners(&self, owners: crate::machine::TurnOwners) {
        *lock(&self.turn_owners) = Some(owners);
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

    /// Installs the verified R2 prompt store snapshot and notifies any registered listener,
    /// then drives again each run that waited for prompts that are here now.
    pub fn set_store_prompts(&self, loaded: crate::flow_store::LoadedPrompts) {
        let hook = lock(&self.store_prompts_hook).clone();
        // The listener first: it is where the stages' prompts are read from, so a stage that
        // sees these prompts here finds them there too.
        if let Some(cb) = hook {
            cb(loaded.clone());
        }
        *lock(&self.store_prompts) = Arc::new(loaded.clone());
        self.release_prompt_waits(&loaded);
    }

    /// Registers a listener invoked whenever [`Self::set_store_prompts`] updates the prompt cache
    /// (also immediately invoked with the current snapshot).
    pub fn on_store_prompts(&self, hook: StorePromptsHook) {
        let current = (*lock(&self.store_prompts)).as_ref().clone();
        *lock(&self.store_prompts_hook) = Some(hook.clone());
        hook(current);
    }

    /// Snapshot of verified R2 store prompts currently loaded.
    pub fn store_prompts(&self) -> Arc<crate::flow_store::LoadedPrompts> {
        lock(&self.store_prompts).clone()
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

    /// Installs the project-scoped sub-agent switch port.
    pub fn set_thread_switch_source(&self, source: Arc<dyn crate::tools::ThreadSwitchSource>) {
        *lock(&self.thread_switch) = Some(source);
    }

    pub(crate) fn thread_switch_source(&self) -> Result<Arc<dyn crate::tools::ThreadSwitchSource>> {
        lock(&self.thread_switch)
            .clone()
            .ok_or_else(|| WorkflowError::invalid("No thread switch source is available."))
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

    /// Overrides the provider hub as the source of account model catalogs.
    pub fn set_models_source(&self, source: Arc<dyn crate::tools::ModelsSource>) {
        *lock(&self.models) = Some(source);
    }

    pub(crate) fn models_source(&self) -> Option<Arc<dyn crate::tools::ModelsSource>> {
        lock(&self.models).clone().or_else(|| {
            self.cfg
                .ports
                .hub
                .clone()
                .map(|hub| hub as Arc<dyn crate::tools::ModelsSource>)
        })
    }

    /// Installs the thread-history port used by `thread.history` (the daemon wires `Threads`).
    pub fn set_thread_history_source(&self, source: Arc<dyn crate::tools::ThreadHistorySource>) {
        *lock(&self.thread_history) = Some(source);
    }

    pub(crate) fn thread_history_source(
        &self,
    ) -> Option<Arc<dyn crate::tools::ThreadHistorySource>> {
        lock(&self.thread_history).clone()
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

    /// Installs the Store B (`tamma-context`) read/search/recall port used by `context.search`,
    /// `context.recall`, and cross-provider handoff enrichment.
    pub fn set_context_source(&self, source: Arc<dyn crate::tools::ContextSource>) {
        *lock(&self.context_source) = Some(source);
    }

    pub(crate) fn context_source(&self) -> Option<Arc<dyn crate::tools::ContextSource>> {
        lock(&self.context_source).clone()
    }

    /// Installs a delayed wake scheduler used by cloud and devrun exponential backoff waits.
    pub fn set_delayed_kicker(&self, kicker: DelayedKicker) {
        *lock(&self.delayed_kicker) = Some(kicker);
    }

    /// Requests a delayed background wake after `delay_ms` milliseconds (no-op without a host
    /// scheduler; periodic `backoff_tick` still sweeps due waits).
    pub(crate) fn kick_after(&self, id: &str, delay_ms: u64) {
        let kicker = lock(&self.delayed_kicker).clone();
        if let Some(k) = kicker {
            k(id.to_owned(), delay_ms);
        }
    }

    /// Test harnesses only: on this engine (which has no test command card to ask the person
    /// on), a test command passed to `workflow.start` counts as the person's confirmed one.
    #[cfg(feature = "test-fixtures")]
    pub fn confirm_caller_test_commands_for_tests(&self) {
        self.caller_test_command_confirmed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test harnesses only: the policy denies `action_key` from now on (see
    /// [`Self::action_decision`]).
    #[cfg(feature = "test-fixtures")]
    pub fn block_action_for_tests(&self, action_key: &str) {
        lock(&self.blocked_actions_for_tests).insert(action_key.to_owned());
    }

    /// Test harnesses only: a step's gate for `action_key` asks the person from now on, so a
    /// run of it waits (see [`Self::asked_for_tests`]).
    #[cfg(feature = "test-fixtures")]
    pub fn ask_person_for_tests(&self, action_key: &str) {
        lock(&self.asked_actions_for_tests).insert(action_key.to_owned());
    }

    /// Whether a test harness made the gate for `action_key` ask the person.
    #[cfg(feature = "test-fixtures")]
    pub(crate) fn asked_for_tests(&self, action_key: &str) -> bool {
        lock(&self.asked_actions_for_tests).contains(action_key)
    }

    /// Test harnesses only: answer a run's wait as the Orchestrator does through
    /// `workflow.answer`, with its authority checks.
    #[cfg(feature = "test-fixtures")]
    pub fn devruns_answer_as_orchestrator_for_tests(
        &self,
        raw: serde_json::Value,
    ) -> crate::error::Result<serde_json::Value> {
        self.devruns_answer(raw, "orchestrator:test", crate::orc::asks::BY)
    }

    /// Test harnesses only: answer a requirements run's wait as the Orchestrator does through
    /// `workflow.answer`, with its checks.
    #[cfg(feature = "test-fixtures")]
    pub fn requirements_answer_as_orchestrator_for_tests(
        &self,
        run_id: &str,
        wait_id: &str,
        choice: &str,
    ) -> crate::error::Result<serde_json::Value> {
        self.requirements_answer_by(
            run_id,
            wait_id,
            choice,
            &serde_json::json!({}),
            None,
            crate::orc::asks::BY,
        )
    }

    /// The policy's decision for `action_key` (a test harness may have blocked it).
    pub(crate) fn action_decision(
        &self,
        action_key: &str,
    ) -> crate::error::Result<crate::governance::Decision> {
        #[cfg(feature = "test-fixtures")]
        if lock(&self.blocked_actions_for_tests).contains(action_key) {
            return Ok(crate::governance::Decision::Denied);
        }
        self.read(|c| Ok(crate::policy::decide(c, action_key)?.decision))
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
        self.store.tx(f)
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction, invoking `on_rollback` while the SQLite
    /// writer lock is still held if `f` or commit fails.
    pub(crate) fn tx_with_rollback<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
        on_rollback: impl FnOnce(),
    ) -> Result<T> {
        self.store.tx_with_rollback(f, on_rollback)
    }

    /// Number of active executions for the desktop quit decision.
    ///
    /// Counts distinct active work items across `workflows` (`status = 'running'`),
    /// `dev_runs` (coding/debug runs with `status = 'active'` that are actively working,
    /// not paused waiting for a person or stalled after a failed call), and
    /// `requirements_runs` (`status = 'active'` and actively working).
    ///
    /// Runs linked to a workflow (`work_workflow_id`) deduplicate against that workflow
    /// and against sibling/child runs (such as a coding run and its debug hand-off) so one
    /// active task is never double-counted.
    pub fn running_workflow_count(&self) -> Result<u64> {
        self.read(|c| {
            // Lock order: `conn -> driving` (no caller acquires `conn` while holding `driving`).
            // Snapshotting `driving` under `conn` prevents any concurrent SQLite commit between
            // reading the rows and sampling `driving`, giving one consistent point-in-time view.
            let driving: std::collections::HashSet<String> =
                lock(&self.driving).keys().cloned().collect();
            let mut active: std::collections::HashSet<(&'static str, String)> =
                std::collections::HashSet::new();

            let mut wf_stmt =
                c.prepare("SELECT workflow_id FROM workflows WHERE status = 'running'")?;
            for id in wf_stmt.query_map([], |row| row.get::<_, String>(0))? {
                active.insert(("workflow", id?));
            }

            let mut dev_stmt = c.prepare(
                "SELECT run_id, parent_run_id, work_workflow_id, phase, waiting_for, last_error
                 FROM dev_runs
                 WHERE status = 'active'",
            )?;
            let dev_rows = dev_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })?;
            for row in dev_rows {
                let (run_id, parent_run_id, work_workflow_id, phase, waiting_for, last_error) =
                    row?;
                if !is_run_working(
                    &phase,
                    &waiting_for,
                    last_error.as_deref(),
                    driving.contains(&run_id),
                ) {
                    continue;
                }
                if let Some(wf_id) = work_workflow_id.filter(|s| !s.is_empty()) {
                    active.insert(("workflow", wf_id));
                } else {
                    let key = parent_run_id.filter(|s| !s.is_empty()).unwrap_or(run_id);
                    active.insert(("devrun", key));
                }
            }

            let mut req_stmt = c.prepare(
                "SELECT run_id, work_workflow_id, phase, waiting_for, last_error
                 FROM requirements_runs
                 WHERE status = 'active'",
            )?;
            let req_rows = req_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?;
            for row in req_rows {
                let (run_id, work_workflow_id, phase, waiting_for, last_error) = row?;
                if !is_run_working(
                    &phase,
                    &waiting_for,
                    last_error.as_deref(),
                    driving.contains(&run_id),
                ) {
                    continue;
                }
                if let Some(wf_id) = work_workflow_id.filter(|s| !s.is_empty()) {
                    active.insert(("workflow", wf_id));
                } else {
                    active.insert(("requirements", run_id));
                }
            }

            Ok(u64::try_from(active.len()).unwrap_or(u64::MAX))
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

    /// Runs `f` with the ended runs while holding this service's database, so no run can
    /// start, resume or finish until `f` returns: whatever `f` deletes for a finished run can't
    /// race the run coming back (a failed run can be resumed). Keep `f` short, and never call
    /// back into this service from it.
    pub fn with_ended_runs<T>(&self, f: impl FnOnce(&crate::EndedRuns) -> T) -> T {
        let conn = lock(&self.store.conn);
        f(&self.ended_in(&conn))
    }

    /// Runs `f` while holding this service's database, like [`Self::with_ended_runs`].
    pub(crate) fn with_runs_held<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        f(&lock(&self.store.conn))
    }

    /// Runs `f` with exclusive mutable access to this service's SQLite connection (used by
    /// `blocks_v1::service_ipc` for atomic `IMMEDIATE` transactions).
    pub(crate) fn with_conn_mut<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let mut conn = lock(&self.store.conn);
        f(&mut conn)
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.store.read(f)
    }

    /// A background investigation can publish its result while the runtime is alive, without
    /// holding the database open across a provider call or reopening it after shutdown.
    pub(crate) fn store_arc(&self) -> Arc<WorkflowStore> {
        Arc::clone(&self.store)
    }

    pub(crate) fn weak_store(&self) -> std::sync::Weak<WorkflowStore> {
        Arc::downgrade(&self.store)
    }

    /// Runs an immediate SQLite transaction and schedules outbox delivery off the caller's thread
    /// so committed approval decisions are handed to the caller immediately even when the event
    /// sink is slow or blocked.
    pub(crate) fn tx_commit_or_rollback_deferred_flush<T, R>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<TxOutcome<T, R>>,
    ) -> Result<TxOutcome<T, R>> {
        let outcome = self.store.tx_commit_or_rollback_no_flush(f)?;
        if matches!(outcome, TxOutcome::Commit(_)) {
            WorkflowStore::schedule_flush(&self.store);
        }
        Ok(outcome)
    }

    /// Runs a read-only query on the dedicated WAL `read_conn` (never contending with the writer
    /// mutex `self.store.conn`).
    pub(crate) fn read_readonly<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = lock(&self.store.read_conn);
        f(&conn)
    }

    /// Runs a read-only query on the bounded reads' own WAL connection behind a worker hand-off
    /// so BOTH lock acquisition AND SQLite query execution are strictly bounded by `deadline`.
    /// On expiry, interrupts that connection (never `read_conn`), discards any late result, and
    /// returns `Ok(None)`.
    pub(crate) fn read_bounded<T: Send + 'static>(
        &self,
        deadline: std::time::Instant,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        WorkflowStore::read_bounded(&self.store, deadline, f)
    }

    /// Test-only: how many held-decision transactions committed durably (waiting for an fsync
    /// under `synchronous = FULL`) so far.
    #[cfg(feature = "test-fixtures")]
    pub fn durable_commits_for_tests(&self) -> u64 {
        self.store
            .durable_commits_for_tests
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test-only: queues a synthetic delay applied during the next `tx_commit_or_rollback_no_flush`
    /// commit (while holding the write connection mutex) to simulate slow SQLite commits.
    #[cfg(feature = "test-fixtures")]
    pub fn push_commit_delay_for_tests(&self, delay: Duration) {
        lock(&self.store.commit_delay_for_tests).push_back(delay);
    }

    /// Delivers committed outbox events to the sink in commit order. Returns how many were
    /// delivered; stops at the first sink failure (retried on the next flush).
    pub fn flush(&self) -> usize {
        // Records of held calls the rules allowed are written first (bounded), so their
        // events go out with the rest.
        self.store.held.drain(crate::held_record::DRAIN_DEADLINE);
        self.store.flush()
    }

    /// Test-only: a slow bounded read, as on a loaded machine. Another thread holds the bounded
    /// reads' connection for `hold` from the moment this returns.
    #[cfg(feature = "test-fixtures")]
    pub fn hold_bounded_reads_for_tests(&self, hold: Duration) {
        let store = Arc::clone(&self.store);
        let (held, is_held) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _conn = lock(&store.bounded_conn);
            let _ = held.send(());
            std::thread::sleep(hold);
        });
        let _ = is_held.recv();
    }

    /// Test-only: holds the held-record writer (a stop before the record is written).
    #[cfg(feature = "test-fixtures")]
    pub fn pause_held_records_for_tests(&self, paused: bool) {
        self.store.held.set_paused_for_tests(paused);
    }

    /// Test-only: makes held-record writes fail but lets probe writes through.
    #[cfg(feature = "test-fixtures")]
    pub fn fail_held_records_only_for_tests(&self, fail: bool) {
        self.store.held.set_fail_records_only_for_tests(fail);
    }

    /// Test-only: the next held-decision journal appends write half a line, then fail.
    #[cfg(feature = "test-fixtures")]
    pub fn tear_held_journal_appends_for_tests(&self, tear: bool) {
        self.store.held.set_tear_appends_for_tests(tear);
    }

    /// Test-only: makes held refusal, expiry and ask commits fail.
    #[cfg(feature = "test-fixtures")]
    pub fn fail_held_decision_commits_for_tests(&self, fail: bool) {
        self.store.held.set_fail_commits_for_tests(fail);
    }

    /// Test-only: makes the rules' own commit of a held decision fail, while the denial written
    /// after it (`record_held_denial`) still commits.
    #[cfg(feature = "test-fixtures")]
    pub fn fail_held_rules_commits_for_tests(&self, fail: bool) {
        self.store.held.set_fail_rules_commits_for_tests(fail);
    }

    /// Test-only: held-decision notes the injected note failure refused so far.
    #[cfg(feature = "test-fixtures")]
    pub fn held_note_failures_for_tests(&self) -> usize {
        self.store.held.note_failures_for_tests()
    }

    /// Test-only: held-decision notes of `kind` stored so far (all runs).
    #[cfg(feature = "test-fixtures")]
    pub fn held_notes_stored_for_tests(&self, kind: &str) -> usize {
        self.store.held.notes_stored_for_tests(kind)
    }

    /// Test-only: every held-decision note to the Orchestrator waits `delay` before it is
    /// stored, as a slow store would make it.
    #[cfg(feature = "test-fixtures")]
    pub fn delay_held_notes_for_tests(&self, delay: Duration) {
        self.store.held.set_note_delay_for_tests(delay);
    }

    /// Test-only: makes the held recorder's Orchestrator notes fail.
    #[cfg(feature = "test-fixtures")]
    pub fn fail_held_notes_for_tests(&self, fail: bool) {
        self.store.held.set_fail_notes_for_tests(fail);
    }

    /// Test-only: failed writes before a held record is parked.
    #[cfg(feature = "test-fixtures")]
    pub fn set_held_record_attempts_for_tests(&self, n: u32) {
        self.store.held.set_max_attempts_for_tests(n);
    }

    /// Test-only: the decision keys of parked held records.
    #[cfg(feature = "test-fixtures")]
    pub fn parked_held_records_for_tests(&self) -> std::collections::HashSet<String> {
        self.store.held.parked_keys_for_tests()
    }

    /// Test-only: held records queued for the writer and not yet written.
    #[cfg(feature = "test-fixtures")]
    pub fn queued_held_records_for_tests(&self) -> usize {
        self.store.held.queued_for_tests()
    }

    /// Test-only: a live-dial read on the shared read connection that keeps a query running for
    /// `hold` first, so a bounded read can time out while it runs.
    #[cfg(feature = "test-fixtures")]
    pub fn slow_dial_read_for_tests(&self, hold: Duration) -> Result<u8> {
        self.read_readonly(|c| {
            let started = std::time::Instant::now();
            while started.elapsed() < hold {
                c.query_row(
                    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n
                     WHERE x < 20000) SELECT count(*) FROM n",
                    [],
                    |r| r.get::<_, i64>(0),
                )?;
            }
            Ok(crate::policy::load_policy(c)?.global_dial)
        })
    }

    /// Test-only: makes every held-record write (and probe) fail, as a broken store would.
    #[cfg(feature = "test-fixtures")]
    pub fn fail_held_records_for_tests(&self, fail: bool) {
        self.store.held.set_fail_writes_for_tests(fail);
    }

    /// Test-only: whether a failed held-record write has stopped automatic approvals.
    #[cfg(feature = "test-fixtures")]
    pub fn held_storage_trouble_for_tests(&self) -> bool {
        self.store.held.in_trouble()
    }
}

impl WorkflowStore {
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

    /// Runs one IMMEDIATE transaction on the writer connection. If `f` or commit fails (or
    /// panics), `on_rollback` runs while the SQLite writer lock is still held so in-memory
    /// state rolled back alongside SQLite is never observed stale by a concurrent writer.
    pub(crate) fn tx_with_rollback<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
        on_rollback: impl FnOnce(),
    ) -> Result<T> {
        struct RollbackGuard<F: FnOnce()>(Option<F>);
        impl<F: FnOnce()> Drop for RollbackGuard<F> {
            fn drop(&mut self) {
                if let Some(f) = self.0.take() {
                    f();
                }
            }
        }
        let out = {
            let mut conn = lock(&self.conn);
            // Declared AFTER `conn` so rollback cleanup runs BEFORE the writer lock drops.
            let mut guard = RollbackGuard(Some(on_rollback));
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            tx.commit()?;
            guard.0.take();
            out
        };
        self.flush();
        Ok(out)
    }

    /// Runs one IMMEDIATE transaction on the writer connection (a durable commit).
    pub(crate) fn tx_commit_or_rollback_no_flush<T, R>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<TxOutcome<T, R>>,
    ) -> Result<TxOutcome<T, R>> {
        let mut conn = lock(&self.conn);
        let out = Self::run_tx_commit_or_rollback(|| self.commit_hook(), &mut conn, f)?;
        #[cfg(feature = "test-fixtures")]
        if matches!(out, TxOutcome::Commit(_)) {
            self.durable_commits_for_tests
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(out)
    }

    /// Test-only (`test-fixtures`): the next queued commit delay, taken only by a commit.
    #[cfg(feature = "test-fixtures")]
    fn commit_hook(&self) -> Option<Duration> {
        lock(&self.commit_delay_for_tests).pop_front()
    }

    #[cfg(not(feature = "test-fixtures"))]
    fn commit_hook(&self) -> Option<Duration> {
        None
    }

    fn run_tx_commit_or_rollback<T, R>(
        injected_delay: impl FnOnce() -> Option<Duration>,
        conn: &mut Connection,
        f: impl FnOnce(&Transaction<'_>) -> Result<TxOutcome<T, R>>,
    ) -> Result<TxOutcome<T, R>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match f(&tx)? {
            TxOutcome::Commit(out) => {
                let injected_delay = injected_delay();
                tx.commit()?;
                if let Some(d) = injected_delay {
                    std::thread::sleep(d);
                }
                Ok(TxOutcome::Commit(out))
            }
            TxOutcome::Rollback(out) => {
                tx.rollback()?;
                Ok(TxOutcome::Rollback(out))
            }
        }
    }

    pub(crate) fn read_bounded<T: Send + 'static>(
        store: &Arc<WorkflowStore>,
        deadline: std::time::Instant,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_store = Arc::clone(store);
        let spawned = std::thread::Builder::new()
            .name("tamma-wf-read-bounded".into())
            .spawn(move || {
                let conn = loop {
                    match worker_store.bounded_conn.try_lock() {
                        Ok(c) => break c,
                        Err(std::sync::TryLockError::Poisoned(p)) => break p.into_inner(),
                        Err(std::sync::TryLockError::WouldBlock) => {
                            if std::time::Instant::now() >= deadline {
                                let _ = tx.send(Ok(None));
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                };
                if std::time::Instant::now() >= deadline {
                    let _ = tx.send(Ok(None));
                    return;
                }
                let _ = tx.send(f(&conn).map(Some));
            });
        if spawned.is_err() {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(res) => res,
            Err(_) => {
                // Deadline expired while acquiring lock or running SQLite query: interrupt the
                // bounded reads' own connection and discard any late result immediately.
                store.bounded_interrupt.interrupt();
                Ok(None)
            }
        }
    }

    /// Coalesced, non-blocking background outbox drain: wakes or spawns at most one worker
    /// thread holding a `Weak<WorkflowStore>` to drain `outbox` to `self.sink` in commit order
    /// without blocking the caller.
    pub(crate) fn schedule_flush(store: &Arc<WorkflowStore>) {
        use std::sync::atomic::Ordering;
        store.flush_requested.store(true, Ordering::Release);
        if store
            .flush_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let weak = Arc::downgrade(store);
        let spawned = std::thread::Builder::new()
            .name("tamma-outbox-flush".into())
            .spawn(move || loop {
                let Some(store) = weak.upgrade() else {
                    return;
                };
                store.flush_requested.store(false, Ordering::Release);
                store.flush();
                if store.flush_requested.load(Ordering::Acquire) {
                    continue;
                }
                store.flush_active.store(false, Ordering::Release);
                // Re-check after clearing `flush_active` to close the lost-wakeup race.
                if store.flush_requested.load(Ordering::Acquire)
                    && store
                        .flush_active
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    continue;
                }
                return;
            });
        if spawned.is_err() {
            store.flush_active.store(false, Ordering::Release);
        }
    }

    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = lock(&self.conn);
        f(&conn)
    }

    /// Delivers the outbox to the sink in commit order, 64 rows a batch, AT LEAST ONCE: rows
    /// are marked delivered after the batch, so a stop, a failed mark or a sink error after some
    /// rows redelivers them. Every receiver dedupes: `store_sink` appends each event under its
    /// UUIDv7 `key` as the store's command id, and the store replays a repeated command instead of
    /// appending it again (`tests/event_contract.rs`, "redelivery must replay").
    fn flush(&self) -> usize {
        let _guard = lock(&self.flush_lock);
        let mut delivered = 0;
        loop {
            let batch = {
                let conn = lock(&self.read_conn);
                match events::pending(&conn, 64) {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::warn!(error = %e, "reading the workflow outbox failed");
                        return delivered;
                    }
                }
            };
            if batch.is_empty() {
                return delivered;
            }
            let mut delivered_ids = Vec::with_capacity(batch.len());
            let mut sink_failed = false;
            for (id, event) in batch {
                if let Err(e) = (self.sink)(&event) {
                    tracing::warn!(error = %e, event_type = %event.event_type, "event sink rejected an outbox event; will retry");
                    sink_failed = true;
                    break;
                }
                delivered_ids.push(id);
            }
            if !delivered_ids.is_empty() {
                let mut conn = lock(&self.conn);
                if let Err(e) = events::mark_delivered_batch(&mut conn, &delivered_ids) {
                    tracing::warn!(error = %e, "marking outbox events delivered failed");
                    return delivered;
                }
                delivered += delivered_ids.len();
            }
            if sink_failed {
                return delivered;
            }
        }
    }
}

impl Workflows {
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

    /// Restart recovery: re-delivers the outbox, settles Juice spends left pending, boots the
    /// resident orchestrator, marks interrupted schedule claims `unknown`, redelivers pending
    /// acceptance requests and drives workflows that were mid-stage when the daemon stopped.
    pub fn recover(&self) -> Result<Value> {
        crate::design_snapshot::sweep(&self.cfg.dir);
        self.flush();
        // Juice creates whose spend was never settled may have been charged: settle each now.
        let design_spends = match self.settle_pending_design_spends() {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(error = %e, "settling pending Juice spends failed");
                0
            }
        };
        let orc = self.orc_boot()?;
        let unknown = self.schedule_recover()?;
        let rerouted = self.redeliver_acceptance()?;
        let help_answered = self.recover_help_answers()?;
        let side_quests_interrupted = self.side_quest_recover()?;
        let wakes = self.watch_recover()?;
        let chat_queues = self.chat_queue_tick()?;
        // Retire any in-flight wait-in-place action cards (e.g. computer-only check/preview
        // approvals) whose polling thread died when the daemon stopped, so no leftover card can
        // block completion and the resumed step asks cleanly if still needed.
        if let Err(e) = self.retire_interrupted_inline_cards() {
            tracing::warn!(error = %e, "retiring interrupted inline approval cards failed");
        }
        let mut resumed = Vec::new();
        if self.cfg.resume_on_recover {
            // Before runs resume: what an ended run left can hold a port or file they need.
            self.stop_left_processes_at_start();
        }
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
            if let Err(e) = self.backoff_tick() {
                tracing::warn!(error = %e, "backoff recovery tick failed");
            }
            if let Err(e) = self.rearm_pending_backoffs() {
                tracing::warn!(error = %e, "re-arming pending backoff wakes failed");
            }
            // A failed run Tamma was about to continue by itself when the daemon stopped.
            match self.auto_continues_pending() {
                Ok(pending) => {
                    for wf in pending {
                        if let Err(e) = self.auto_continue(&wf) {
                            tracing::warn!(workflow_id = %wf, error = %e, "auto-continue failed");
                        }
                    }
                }
                Err(e) => tracing::warn!(error = %e, "listing runs to continue failed"),
            }
            // In the background where there is one, each on its own: a drive can last as long as
            // its run (a Tamma AI run is watched until it ends), and the other runs and
            // everything that waits for the recovery (schedules, watchers) must not wait for it.
            let background = self.has_kicker();
            for wf in self.running_workflows()? {
                if background {
                    self.kick(&wf);
                    resumed.push(serde_json::json!({"workflow_id": wf, "status": "started"}));
                    continue;
                }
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
            "design_spends_settled": design_spends,
            "schedule_unknown": unknown,
            "acceptance_redelivered": rerouted,
            "help_answered": help_answered,
            "side_quests_interrupted": side_quests_interrupted,
            "wakes_redelivered": wakes,
            "chat_queues_resumed": chat_queues,
            "resumed": resumed,
            "requirements_open": requirements,
            "devruns_open": devruns,
        }))
    }

    /// Retires pending wait-in-place action cards (`subject.inline_wait == true`) left behind
    /// by an earlier daemon start (`daemon_start_id != self.instance_id`). Live cards opened by
    /// this daemon start are left untouched so async startup recovery never races with them.
    fn retire_interrupted_inline_cards(&self) -> Result<usize> {
        let now = self.now();
        let instance_id = &self.instance_id;
        self.tx(|tx| {
            let ids: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT t.bookmark_id
                     FROM tasks t
                     JOIN bookmarks b ON b.bookmark_id = t.bookmark_id
                     WHERE t.state = 'pending'
                       AND b.closed_at IS NULL
                       AND t.kind = 'action'
                       AND json_extract(t.subject, '$.inline_wait') = 1
                       AND COALESCE(json_extract(t.subject, '$.daemon_start_id'), '') <> ?1",
                )?;
                let rows =
                    stmt.query_map(rusqlite::params![instance_id], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let count = ids.len();
            for id in ids {
                crate::tasks::consume_bookmark(
                    tx,
                    &id,
                    "superseded",
                    &serde_json::json!({"decision": "superseded"}),
                    &now,
                )?;
                crate::tasks::cancel_task_for_bookmark(tx, &id, &now)?;
            }
            Ok(count)
        })
    }
}

/// Whether an active (`status = 'active'`) dev or requirements run is currently working
/// (as opposed to paused waiting for a person, waiting passively on a hand-off, or stalled
/// after a failed call with no live driver).
fn is_run_working(
    phase: &str,
    waiting_for: &str,
    last_error: Option<&str>,
    is_driving: bool,
) -> bool {
    let waiting_for_person =
        phase == crate::requirements::store::phase::HUMAN && waiting_for == "human";
    let stalled = last_error.is_some() && !is_driving;
    let active_phase = matches!(
        phase,
        crate::requirements::store::phase::START
            | crate::requirements::store::phase::STEP
            | crate::requirements::store::phase::RESPOND
    );
    !waiting_for_person && !stalled && (active_phase || is_driving)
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

    fn open_test_workflows() -> (tempfile::TempDir, Workflows) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = WorkflowsConfig::new(
            dir.path().join("workflows"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = Workflows::open(cfg, crate::events::null_sink()).unwrap();
        (dir, wf)
    }

    fn insert_workflow(wf: &Workflows, workflow_id: &str, status: &str) {
        wf.tx(|tx| {
            tx.execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, created_at, updated_at)
                 VALUES (?1, 'adl.issue-to-pr', 1, 'ISSUE-1', 'proj', 'corr', ?2, 0, 1, 0, '{}',
                    '[]', '{}', '{}', '2026-12-04T00:00:00.000Z', '2026-12-04T00:00:00.000Z')",
                params![workflow_id, status],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn ended_runs_are_read_with_the_database_held() {
        let (_dir, wf) = open_test_workflows();
        insert_workflow(&wf, "wf-done", "completed");
        insert_workflow(&wf, "wf-failed", "failed");
        insert_workflow(&wf, "wf-live", "waiting");
        for (id, verdict) in [("wf-open", "not_finished"), ("wf-merge", "ready_to_merge")] {
            insert_workflow(&wf, id, "completed");
            wf.tx(|tx| {
                tx.execute(
                    "UPDATE workflows SET outputs = json_object('completion_check',
                        json_object('verdict', ?2)) WHERE workflow_id = ?1",
                    params![id, verdict],
                )?;
                Ok(())
            })
            .unwrap();
        }
        // Its coding run still works.
        insert_workflow(&wf, "wf-parent", "completed");
        insert_dev_run(
            &wf,
            "dr-1",
            "coding",
            None,
            Some("wf-parent"),
            "active",
            "work",
            "",
            None,
        );
        let seen = wf.with_ended_runs(|runs| {
            // No run can start, resume or finish while the caller looks.
            assert!(wf.store.conn.try_lock().is_err());
            runs.clone()
        });
        let set = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
        let want = crate::EndedRuns {
            ended: set(&["wf-done", "wf-failed", "wf-open", "wf-merge", "wf-parent"]),
            // Something still works for the one whose coding run is open.
            at_rest: set(&["wf-done", "wf-failed", "wf-open", "wf-merge"]),
            can_go_on: set(&["wf-failed", "wf-open", "wf-merge"]),
        };
        assert_eq!(seen, want);
        assert_eq!(wf.ended_runs(), want);
        // Released afterwards.
        assert!(wf.store.conn.try_lock().is_ok());
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_dev_run(
        wf: &Workflows,
        run_id: &str,
        kind: &str,
        parent_run_id: Option<&str>,
        work_workflow_id: Option<&str>,
        status: &str,
        phase: &str,
        waiting_for: &str,
        last_error: Option<&str>,
    ) {
        wf.tx(|tx| {
            tx.execute(
                "INSERT INTO dev_runs (run_id, kind, workflow_id, engine, parent_run_id,
                    work_workflow_id, work_stage, project_id, thread_id, wire_thread_id, origin,
                    status, phase, stage, waiting_for, last_error, started_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 'adl.coding', 'local', ?3, ?4, 'implement/devrun', 'proj',
                    'orc:proj', 't-wire', 'issue', ?5, ?6, 'red', ?7, ?8, 1000, 1000)",
                params![
                    run_id,
                    kind,
                    parent_run_id,
                    work_workflow_id,
                    status,
                    phase,
                    waiting_for,
                    last_error
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_requirements_run(
        wf: &Workflows,
        run_id: &str,
        work_workflow_id: Option<&str>,
        status: &str,
        phase: &str,
        waiting_for: &str,
        last_error: Option<&str>,
    ) {
        wf.tx(|tx| {
            tx.execute(
                "INSERT INTO requirements_runs (run_id, workflow_id, engine, work_workflow_id,
                    project_id, thread_id, wire_thread_id, origin, status, phase, stage,
                    waiting_for, max_rounds, last_error, started_at_ms, updated_at_ms)
                 VALUES (?1, 'adl.requirements', 'local', ?2, 'proj', 'orc:proj', 't-wire',
                    'chat', ?3, ?4, 'assess', ?5, 3, ?6, 1000, 1000)",
                params![
                    run_id,
                    work_workflow_id,
                    status,
                    phase,
                    waiting_for,
                    last_error
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    /// D15-6b: a second top-level flow starts concurrently in its own sub-thread even while
    /// another requirements run is open in the same project (no `WORKFLOW.START.REQUIREMENTS_OPEN`
    /// refusal), and its requirements run is attached to its own flow sub-thread instead of
    /// `orc:<project>`.
    #[test]
    fn a_second_flow_starts_concurrently_while_a_requirements_run_is_open() {
        let (_dir, wf) = open_test_workflows();
        insert_requirements_run(&wf, "req-open", None, "active", "step", "step", None);
        let started = wf
            .workflow_start(
                serde_json::json!({"definition_id": "adl.plan", "project_id": "proj", "brief": "x",
                    "wait": false,
                    "requirements": {"origin": "chat", "request_id": "m-1"}}),
                "local:test",
            )
            .unwrap();
        let wf_id = started["workflow_id"].as_str().unwrap();
        assert_eq!(started["flow_thread_id"], wf_id);
        assert_ne!(started["flow_thread_id"], "orc:proj");
        assert_eq!(started["requirements"]["thread_id"], wf_id);
    }

    #[test]
    fn running_workflow_count_includes_active_devrun_on_waiting_workflow() {
        let (_dir, wf) = open_test_workflows();
        assert_eq!(wf.running_workflow_count().unwrap(), 0);

        // Workflow waiting on its devrun gate: previously returned 0!
        insert_workflow(&wf, "wf-1", "waiting");
        assert_eq!(wf.running_workflow_count().unwrap(), 0);

        insert_dev_run(
            &wf,
            "cod-1",
            "coding",
            None,
            Some("wf-1"),
            "active",
            "step",
            "step",
            None,
        );
        assert_eq!(wf.running_workflow_count().unwrap(), 1);
    }

    #[test]
    fn running_workflow_count_includes_active_requirements_runs() {
        let (_dir, wf) = open_test_workflows();
        insert_workflow(&wf, "wf-1", "waiting");
        insert_requirements_run(&wf, "req-1", Some("wf-1"), "active", "step", "step", None);
        assert_eq!(wf.running_workflow_count().unwrap(), 1);

        // Standalone requirements run (no parent workflow) counts separately.
        insert_requirements_run(&wf, "req-2", None, "active", "start", "step", None);
        assert_eq!(wf.running_workflow_count().unwrap(), 2);

        // Answering a human wait puts phase='respond' while waiting_for stays 'human'.
        insert_requirements_run(&wf, "req-3", None, "active", "respond", "human", None);
        assert_eq!(wf.running_workflow_count().unwrap(), 3);
    }

    #[test]
    fn running_workflow_count_ignores_terminal_waiting_for_person_and_stalled_runs() {
        let (_dir, wf) = open_test_workflows();
        insert_workflow(&wf, "wf-1", "waiting");

        for (i, status) in ["completed", "halted", "escalated", "cancelled"]
            .iter()
            .enumerate()
        {
            insert_dev_run(
                &wf,
                &format!("cod-end-{i}"),
                "coding",
                None,
                Some("wf-1"),
                status,
                "done",
                "none",
                None,
            );
            insert_requirements_run(
                &wf,
                &format!("req-end-{i}"),
                Some("wf-1"),
                status,
                "done",
                "none",
                None,
            );
        }
        // Paused waiting for the person to answer questions or approve: no agent working.
        insert_dev_run(
            &wf,
            "dbg-human",
            "debug",
            None,
            Some("wf-1"),
            "active",
            "human",
            "human",
            None,
        );
        insert_requirements_run(
            &wf,
            "req-human",
            Some("wf-1"),
            "active",
            "human",
            "human",
            None,
        );
        // Stalled after a failed call with no live driver.
        insert_dev_run(
            &wf,
            "cod-stalled",
            "coding",
            None,
            Some("wf-1"),
            "active",
            "step",
            "step",
            Some("network timeout"),
        );
        insert_requirements_run(
            &wf,
            "req-stalled",
            Some("wf-1"),
            "active",
            "step",
            "step",
            Some("network timeout"),
        );
        assert_eq!(wf.running_workflow_count().unwrap(), 0);

        // While a driver actively retries a previously failed run, it counts as active.
        lock(&wf.driving).insert("cod-stalled".into(), false);
        assert_eq!(wf.running_workflow_count().unwrap(), 1);
        lock(&wf.driving).remove("cod-stalled");
        assert_eq!(wf.running_workflow_count().unwrap(), 0);
    }

    #[test]
    fn running_workflow_count_snapshots_driving_under_conn_lock_for_concurrent_retries() {
        let (_dir, wf) = open_test_workflows();
        let wf = Arc::new(wf);
        insert_workflow(&wf, "wf-dev", "waiting");
        insert_dev_run(
            &wf,
            "cod-retry",
            "coding",
            None,
            Some("wf-dev"),
            "active",
            "step",
            "step",
            Some("transient error"),
        );
        insert_workflow(&wf, "wf-req", "waiting");
        insert_requirements_run(
            &wf,
            "req-retry",
            Some("wf-req"),
            "active",
            "step",
            "step",
            Some("transient error"),
        );
        assert_eq!(wf.running_workflow_count().unwrap(), 0);

        for run_id in ["cod-retry", "req-retry"] {
            // Hold `conn` while another thread enters `running_workflow_count()`, then claim
            // `driving` before releasing `conn` (while `last_error` is still set in SQLite).
            // Because `driving` is sampled inside `self.read()`, the live retry is seen as 1.
            let conn_guard = lock(&wf.store.conn);
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let wf_reader = Arc::clone(&wf);
            let reader = std::thread::spawn(move || {
                started_tx.send(()).unwrap();
                wf_reader.running_workflow_count().unwrap()
            });
            started_rx.recv().unwrap();
            std::thread::sleep(Duration::from_millis(20));
            lock(&wf.driving).insert(run_id.into(), false);
            drop(conn_guard);

            assert_eq!(reader.join().unwrap(), 1);
            lock(&wf.driving).remove(run_id);
        }
        assert_eq!(wf.running_workflow_count().unwrap(), 0);
    }

    #[test]
    fn running_workflow_count_avoids_double_counting_parent_and_child_runs() {
        let (_dir, wf) = open_test_workflows();

        // Running workflow + linked active dev_run + linked active requirements_run => 1.
        insert_workflow(&wf, "wf-1", "running");
        insert_dev_run(
            &wf,
            "cod-1",
            "coding",
            None,
            Some("wf-1"),
            "active",
            "step",
            "step",
            None,
        );
        insert_requirements_run(&wf, "req-1", Some("wf-1"), "active", "step", "step", None);
        assert_eq!(wf.running_workflow_count().unwrap(), 1);

        // Coding run handed off to a debug child on a waiting workflow => 1 (not 2).
        insert_workflow(&wf, "wf-2", "waiting");
        insert_dev_run(
            &wf,
            "cod-2",
            "coding",
            None,
            Some("wf-2"),
            "active",
            "human",
            "debug",
            None,
        );
        insert_dev_run(
            &wf,
            "dbg-2",
            "debug",
            Some("cod-2"),
            Some("wf-2"),
            "active",
            "step",
            "step",
            None,
        );
        assert_eq!(wf.running_workflow_count().unwrap(), 2);

        // Standalone coding run + debug hand-off child (no work_workflow_id) => 1 (not 2).
        insert_dev_run(
            &wf, "cod-3", "coding", None, None, "active", "step", "step", None,
        );
        insert_dev_run(
            &wf,
            "dbg-3",
            "debug",
            Some("cod-3"),
            None,
            "active",
            "step",
            "step",
            None,
        );
        assert_eq!(wf.running_workflow_count().unwrap(), 3);
    }
}
