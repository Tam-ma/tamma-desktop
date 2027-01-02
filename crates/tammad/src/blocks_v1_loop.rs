//! Daemon run loop and production `DriverPort` adapter for `blocks.v1` (R1, R2, R11b).
//!
//! Responsibilities:
//! - One run = one serialized loop (`run_locks` per `run_id`).
//! - Persists `run_id` (`record_start_sent`) BEFORE `POST /v1/runs/start`.
//! - Persists `LocalRunExpectation` (routes of reported block, inputs, state, exhausted outer
//!   counters, and raw server fingerprint) in SQLite alongside every accepted block/report.
//! - On a fresh process session (after restart), queries `POST /v1/runs/where` through
//!   `where_is_run_checked` FIRST before sending any report or starting any step.
//! - Routes every HTTP 200 answer through `start_run_checked`, `send_report_checked`, and
//!   `where_is_run_checked`; semantic contradictions never auto-end the run and instead persist
//!   the `where_block_mismatch` card while keeping saved work and saved report.
//! - `DaemonDriverPort::live_work_snapshot` uses `compute_live_work_snapshot_readonly` (the exact
//!   same digest function over SQLite texts + on-disk tracked files as person cards, R11b).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use tamma_brain_client::blocks_v1::{
    BlocksV1Client, CheckedServerOutcome, LocalRunExpectation, Runs200Answer, RunsCallOutcome,
    RunsEndRequest, RunsReportRequest, RunsStartCheckedErr, RunsStartOutcome, RunsStartRequest,
    RunsWhereRequest,
};
use tamma_workflows::blocks_v1::approvals::{CardAnswer, LiveWorkSnapshot, ShownCard};
use tamma_workflows::blocks_v1::driver::{DriverOutcome, DriverPort, ServerBlock};
use tamma_workflows::blocks_v1::one_move::{self, OutboundAction};
use tamma_workflows::blocks_v1::pre_start::PreStartInput;
use tamma_workflows::blocks_v1::restart_recovery::RestartDecision;
use tamma_workflows::blocks_v1::runner::AiStepReply;
#[cfg(any(test, feature = "test-fixtures"))]
use tamma_workflows::blocks_v1::runner::RunnerFaults;
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::service_ipc::{
    compute_live_work_snapshot_readonly, PersistedRunExpectation, PreparedBlockStep,
};
use tamma_workflows::blocks_v1::who_checks::AuthorRecord;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::processes::{OsProcesses, ProcessControl, Signal, Target};
use tamma_workflows::Workflows;
use tokio_util::sync::CancellationToken;

/// Execution adapter plugged into [`DaemonDriverPort`] for AI tasks, checks, level/Orchestrator
/// questions, deterministic looks, and records.
pub trait StepExecutor: Send + std::fmt::Debug {
    fn pre_start_input(&mut self, _run_id: &str, _stage: &Value) -> Option<PreStartInput> {
        None
    }
    fn pre_start_input_with_reads(
        &mut self,
        run_id: &str,
        stage: &Value,
        _resolved_reads: &[String],
    ) -> Option<PreStartInput> {
        self.pre_start_input(run_id, stage)
    }
    fn provider_waiting_reason(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    fn who_checks_card_request(
        &mut self,
        _run_id: &str,
        _stage: &Value,
    ) -> Option<tamma_workflows::blocks_v1::driver::WhoChecksCardRequest> {
        None
    }
    fn selected_checker_info(
        &mut self,
        _run_id: &str,
        _stage: &Value,
    ) -> Option<(
        String,
        String,
        tamma_workflows::blocks_v1::who_checks::CheckedByKind,
    )> {
        None
    }
    fn no_ai_usable_reason(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    fn has_other_ai_to_choose(&mut self, _run_id: &str, _stage: &Value) -> bool {
        false
    }
    fn selected_ai_identity(&mut self, _run_id: &str, _stage: &Value) -> Option<(String, String)> {
        None
    }
    fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
        true
    }
    fn project_areas_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    fn changed_files_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    fn tracked_files(&mut self, _run_id: &str, _stage: &Value) -> Vec<String> {
        Vec::new()
    }
    fn run_folder(&mut self, _run_id: &str) -> Option<PathBuf> {
        None
    }
    /// Runs any pending short contract trial requested via `"Try again"` on a `before_ai_start`
    /// card for an unproven CLI version (Y5, CONTRACT 114-115). Called outside the SQLite lock.
    fn run_pending_program_trial_if_requested(&mut self, _run_id: &str) {}

    fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>);
    /// Cancellable variant executed on a dedicated blocking thread with NO SQLite lock held (U2).
    /// Implementations that spawn a child AI process should invoke `on_pid(pid, start_time)` as
    /// soon as the process starts so restart recovery can verify whether it is gone (U4).
    fn run_task_cancellable(
        &mut self,
        stage: &Value,
        brief: &str,
        _canonical_reads: &[String],
        _cancel: CancellationToken,
        _on_pid: Arc<dyn Fn(u32, u64) + Send + Sync>,
    ) -> (AiStepReply, Option<String>) {
        self.run_task(stage, brief)
    }
    /// Returns the work author captured during the most recent `run_task_cancellable` call so
    /// Phase 3 can commit result text and author provenance in one transaction (CC7).
    fn take_pending_author_record(&mut self) -> Option<AuthorRecord> {
        None
    }
    fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer;
    fn check_look_supported(&mut self, _stage: &Value) -> std::result::Result<(), String> {
        Ok(())
    }
    fn run_look_with_text(&mut self, stage: &Value) -> (Option<String>, String);
    fn run_record(&mut self, stage: &Value) -> (String, String);
}

/// Extracts local-only `(project_id, run_folder)` from `params` (or legacy keys in `inputs`) and
/// strips all local filesystem path keys (`workspace_path`, `repo_path`, `folder`, `run_folder`)
/// from `inputs` so the server never receives local folder paths (W8).
pub fn extract_and_strip_local_meta(
    params: &Value,
    inputs: &mut Value,
) -> (Option<String>, Option<String>) {
    let pick_str = |v: &Value, keys: &[&str]| -> Option<String> {
        for k in keys {
            if let Some(s) = v.get(*k).and_then(Value::as_str) {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_owned());
                }
            }
        }
        None
    };
    let project_id =
        pick_str(params, &["project_id"]).or_else(|| pick_str(inputs, &["project_id"]));
    let folder_keys = ["run_folder", "workspace_path", "repo_path", "folder"];
    let run_folder = pick_str(params, &folder_keys).or_else(|| pick_str(inputs, &folder_keys));
    if let Some(obj) = inputs.as_object_mut() {
        for k in folder_keys {
            obj.remove(k);
        }
    }
    (project_id, run_folder)
}

/// Fail-closed default executor used when no live AI provider executor is attached yet.
#[derive(Debug, Default)]
pub struct UnavailableStepExecutor;

impl StepExecutor for UnavailableStepExecutor {
    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        (
            AiStepReply::Failed {
                maybe_text: Some("no AI provider executor is configured for this run".to_owned()),
            },
            None,
        )
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        tamma_workflows::blocks_v1::driver::person_choice_answer(&card.question_id, "", false)
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (None, String::new())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        (String::new(), String::new())
    }
}

/// Production `DriverPort` implementation for the daemon run loop (R1, R11b).
///
/// Computes `live_work_snapshot` and `work_is_showable` via
/// [`compute_live_work_snapshot_readonly`] (the exact same digest function over `blocks_v1_texts`
/// and on-disk `tracked_files` used by person cards) so automation levels and the Orchestrator
/// hash tracked files identically to person cards.
#[derive(Debug)]
pub struct DaemonDriverPort {
    db_path: PathBuf,
    default_tracked_files: Vec<String>,
    executor: Arc<Mutex<Box<dyn StepExecutor>>>,
}

impl DaemonDriverPort {
    pub fn new(
        db_path: PathBuf,
        default_tracked_files: Vec<String>,
        executor: Box<dyn StepExecutor>,
    ) -> Self {
        Self {
            db_path,
            default_tracked_files,
            executor: Arc::new(Mutex::new(executor)),
        }
    }

    fn executor_arc(&self) -> Arc<Mutex<Box<dyn StepExecutor>>> {
        self.executor.clone()
    }

    fn run_folder(&self, run_id: &str, block: &ServerBlock) -> Option<PathBuf> {
        if let Some(p) = self
            .executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .run_folder(run_id)
        {
            return Some(p);
        }
        block
            .inputs
            .get("workspace_path")
            .or_else(|| block.inputs.get("repo_path"))
            .or_else(|| block.inputs.get("folder"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }

    fn effective_tracked_files(&mut self, run_id: &str, stage: &Value) -> Vec<String> {
        let stage_files = self
            .executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tracked_files(run_id, stage);
        if stage_files.is_empty() {
            self.default_tracked_files.clone()
        } else {
            stage_files
        }
    }

    fn stage_reads(stage: &Value) -> Vec<String> {
        stage
            .get("reads")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl DriverPort for DaemonDriverPort {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pre_start_input(run_id, stage)
    }

    fn pre_start_input_with_reads(
        &mut self,
        run_id: &str,
        stage: &Value,
        resolved_reads: &[String],
    ) -> Option<PreStartInput> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pre_start_input_with_reads(run_id, stage, resolved_reads)
    }

    fn provider_waiting_reason(&mut self, run_id: &str, stage: &Value) -> Option<String> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .provider_waiting_reason(run_id, stage)
    }

    fn who_checks_card_request(
        &mut self,
        run_id: &str,
        stage: &Value,
    ) -> Option<tamma_workflows::blocks_v1::driver::WhoChecksCardRequest> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .who_checks_card_request(run_id, stage)
    }

    fn selected_checker_info(
        &mut self,
        run_id: &str,
        stage: &Value,
    ) -> Option<(
        String,
        String,
        tamma_workflows::blocks_v1::who_checks::CheckedByKind,
    )> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .selected_checker_info(run_id, stage)
    }

    fn no_ai_usable_reason(&mut self, run_id: &str, stage: &Value) -> Option<String> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .no_ai_usable_reason(run_id, stage)
    }

    fn has_other_ai_to_choose(&mut self, run_id: &str, stage: &Value) -> bool {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .has_other_ai_to_choose(run_id, stage)
    }

    fn selected_ai_identity(&mut self, run_id: &str, stage: &Value) -> Option<(String, String)> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .selected_ai_identity(run_id, stage)
    }

    fn live_work_snapshot(&mut self, run_id: &str, stage: &Value) -> Option<LiveWorkSnapshot> {
        let reads = Self::stage_reads(stage);
        let files = self.effective_tracked_files(run_id, stage);
        compute_live_work_snapshot_readonly(&self.db_path, run_id, &reads, &files)
            .ok()
            .flatten()
    }

    fn work_is_showable(&mut self, run_id: &str, stage: &Value) -> bool {
        if !self
            .executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .work_is_showable(run_id, stage)
        {
            return false;
        }
        let reads = Self::stage_reads(stage);
        let files = self.effective_tracked_files(run_id, stage);
        compute_live_work_snapshot_readonly(&self.db_path, run_id, &reads, &files)
            .ok()
            .flatten()
            .is_some()
    }

    fn project_areas_summary(&mut self, run_id: &str, stage: &Value) -> Option<String> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .project_areas_summary(run_id, stage)
    }

    fn changed_files_summary(&mut self, run_id: &str, stage: &Value) -> Option<String> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .changed_files_summary(run_id, stage)
    }

    fn tracked_files(&mut self, run_id: &str, stage: &Value) -> Vec<String> {
        self.effective_tracked_files(run_id, stage)
    }

    fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .run_task(stage, brief)
    }

    fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .answer_question(stage, card)
    }

    fn check_look_supported(&mut self, stage: &Value) -> std::result::Result<(), String> {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .check_look_supported(stage)
    }

    fn run_look(&mut self, stage: &Value) -> String {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .run_look_with_text(stage)
            .1
    }

    fn run_look_with_text(&mut self, stage: &Value) -> (Option<String>, String) {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .run_look_with_text(stage)
    }

    fn run_record(&mut self, stage: &Value) -> (String, String) {
        self.executor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .run_record(stage)
    }
}

/// Outcome of one tick of [`BlocksV1RunLoop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopTickOutcome {
    /// Server handed out a new or resumed block; ready to step.
    BlockReady { block_number: u64 },
    /// One step inside the active block advanced.
    Stepped { stage_id: String },
    /// Block reached an exit and durably saved its report; next tick sends it.
    ReportSaved { result: String },
    /// Waiting on a persisted open card (flow question, app card, or late-no card).
    WaitingForCard { card_id: Option<String> },
    /// Server returned a valid-form answer contradicting local state; `where_block_mismatch` card
    /// persisted and saved work/report kept.
    MismatchCard { card_id: String, reason: String },
    /// Run ended cleanly on the server.
    RunEnded { ended: String },
    /// Server or validator clearly refused the request.
    Refused { reason: String },
    /// Transient transport/auth/update condition; retry later.
    RetryLater { reason: String },
}

/// Converts a validated wire `Runs200Answer::Block(Value)` into a [`ServerBlock`].
pub fn server_block_from_wire(
    computer: &str,
    inputs: &Map<String, Value>,
    wire: &Value,
) -> Result<ServerBlock, String> {
    let run_id = wire
        .get("run_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "wire block missing run_id".to_owned())?
        .to_owned();
    let flow = wire
        .get("flow")
        .and_then(Value::as_str)
        .ok_or_else(|| "wire block missing flow".to_owned())?
        .to_owned();
    let version = wire
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "wire block missing version".to_owned())?
        .to_owned();
    let number = wire
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| "wire block missing number".to_owned())?;
    let definition = wire
        .get("definition")
        .cloned()
        .ok_or_else(|| "wire block missing definition".to_owned())?;
    let parts = wire
        .get("parts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let settings = wire
        .get("settings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let texts = wire
        .get("texts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let ends_as_done = wire
        .get("ends_as_done")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let initial_state = wire
        .get("state")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Ok(ServerBlock {
        run_id,
        computer: computer.to_owned(),
        flow,
        version,
        number,
        definition,
        parts,
        settings,
        texts,
        ends_as_done,
        inputs: inputs.clone(),
        initial_state,
    })
}

fn expectation_from_persisted(p: &PersistedRunExpectation) -> LocalRunExpectation {
    let reported_block_routes = p
        .reported_block_routes_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Map<String, Value>>(s).ok());
    let run_inputs =
        serde_json::from_str::<Map<String, Value>>(&p.run_inputs_json).unwrap_or_default();
    let run_input_names: BTreeSet<String> = run_inputs.keys().cloned().collect();
    let reported_state =
        serde_json::from_str::<Map<String, Value>>(&p.reported_state_json).unwrap_or_default();
    let exhausted_outer_counters =
        serde_json::from_str::<BTreeSet<String>>(&p.exhausted_outer_counters_json)
            .unwrap_or_default();
    let reported_block_name = p
        .current_block_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| {
            v.get("block")
                .or_else(|| v.pointer("/definition/stage_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    LocalRunExpectation {
        reported_result: None,
        reported_block_routes,
        run_input_names,
        run_inputs,
        reported_state,
        exhausted_outer_counters,
        known_outer_counters_in_block: BTreeSet::new(),
        reported_block_name,
        picture: Default::default(),
    }
}

fn expectation_to_persisted(
    run_id: &str,
    computer: &str,
    flow: &str,
    version: &str,
    current_block: Option<&ServerBlock>,
    local: &LocalRunExpectation,
    last_server_fingerprint: Option<String>,
) -> Result<PersistedRunExpectation, String> {
    let current_block_json = current_block
        .map(|b| serde_json::to_string(b).map_err(|e| format!("serialize block: {e}")))
        .transpose()?;
    let reported_block_routes_json = current_block
        .and_then(|b| b.definition.get("routes").and_then(Value::as_object))
        .or(local.reported_block_routes.as_ref())
        .map(|r| serde_json::to_string(r).map_err(|e| format!("serialize routes: {e}")))
        .transpose()?;
    let run_inputs_json =
        serde_json::to_string(&local.run_inputs).map_err(|e| format!("serialize inputs: {e}"))?;
    let reported_state_json = serde_json::to_string(&local.reported_state)
        .map_err(|e| format!("serialize state: {e}"))?;
    let exhausted_outer_counters_json = serde_json::to_string(&local.exhausted_outer_counters)
        .map_err(|e| format!("serialize exhausted counters: {e}"))?;
    Ok(PersistedRunExpectation {
        run_id: run_id.to_owned(),
        computer: computer.to_owned(),
        flow: flow.to_owned(),
        version: version.to_owned(),
        current_block_json,
        reported_block_routes_json,
        run_inputs_json,
        reported_state_json,
        exhausted_outer_counters_json,
        last_server_fingerprint,
    })
}

/// Daemon-side `blocks.v1` run loop (R1).
///
/// Serializes all work per `run_id` ("one run = one loop"), checks `where` first on a fresh
/// process session, persists `LocalRunExpectation` alongside every accepted block/report, and
/// drives `BlockDriver::step_once_interactive` through [`DaemonDriverPort`].
#[derive(Debug)]
pub struct BlocksV1RunLoop {
    wf: Arc<Workflows>,
    client: BlocksV1Client,
    supported_piece: u32,
    #[cfg(any(test, feature = "test-fixtures"))]
    faults: RunnerFaults,
    process_control: Arc<dyn ProcessControl>,
    run_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    where_checked_runs: Mutex<HashSet<String>>,
    active_cancels: Arc<Mutex<HashMap<String, CancellationToken>>>,
    waiting_reasons: Mutex<HashMap<String, String>>,
    /// Per-run `Retry-After` deadlines (X8) so a rate-limited run waits its own delay without
    /// blocking other runs.
    retry_not_before: Mutex<HashMap<String, std::time::Instant>>,
    /// Bounded concurrency permit pool for simultaneous AI steps across runs (X5).
    ai_concurrency: Arc<tokio::sync::Semaphore>,
    /// Per-run accumulated `FlowPicture` across ticks so cross-block reachability and 3,000-step
    /// limits persist across every report/where round-trip (Tests B, H, I, J).
    run_pictures: Mutex<HashMap<String, tamma_brain_client::blocks_v1::FlowPicture>>,
    /// Active signed-in Brain account ID (X4). When set, starts are tagged with this account and
    /// caretaker sweeps skip runs owned by another account; changing accounts clears `where` cache.
    active_account_id: Mutex<Option<String>>,
}

struct ActiveCancelGuard {
    map: Arc<Mutex<HashMap<String, CancellationToken>>>,
    run_id: String,
}

impl Drop for ActiveCancelGuard {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.run_id);
    }
}

impl BlocksV1RunLoop {
    /// Production constructor using [`SUPPORTED_BLOCKS_V1_PIECE`] and [`OsProcesses`].
    pub fn new(wf: Arc<Workflows>, client: BlocksV1Client) -> Self {
        Self::with_piece(wf, client, SUPPORTED_BLOCKS_V1_PIECE)
    }

    /// Constructor with explicit `supported_piece` and no fault switches (V7).
    pub fn with_piece(wf: Arc<Workflows>, client: BlocksV1Client, supported_piece: u32) -> Self {
        Self {
            wf,
            client,
            supported_piece,
            #[cfg(any(test, feature = "test-fixtures"))]
            faults: RunnerFaults::none(),
            process_control: Arc::new(OsProcesses),
            run_locks: Mutex::new(HashMap::new()),
            where_checked_runs: Mutex::new(HashSet::new()),
            active_cancels: Arc::new(Mutex::new(HashMap::new())),
            waiting_reasons: Mutex::new(HashMap::new()),
            retry_not_before: Mutex::new(HashMap::new()),
            ai_concurrency: Arc::new(tokio::sync::Semaphore::new(4)),
            run_pictures: Mutex::new(HashMap::new()),
            active_account_id: Mutex::new(None),
        }
    }

    /// Test-only constructor with explicit `supported_piece` and [`RunnerFaults`] for rule-removal
    /// mutation verification (T4, V7).
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_piece_and_faults(
        wf: Arc<Workflows>,
        client: BlocksV1Client,
        supported_piece: u32,
        faults: RunnerFaults,
    ) -> Self {
        Self::with_process_control(wf, client, supported_piece, faults, Arc::new(OsProcesses))
    }

    /// Test-only constructor accepting an explicit [`ProcessControl`] and [`RunnerFaults`] for
    /// deterministic U4 restart tests (V7).
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_process_control(
        wf: Arc<Workflows>,
        client: BlocksV1Client,
        supported_piece: u32,
        faults: RunnerFaults,
        process_control: Arc<dyn ProcessControl>,
    ) -> Self {
        Self {
            wf,
            client,
            supported_piece,
            faults,
            process_control,
            run_locks: Mutex::new(HashMap::new()),
            where_checked_runs: Mutex::new(HashSet::new()),
            active_cancels: Arc::new(Mutex::new(HashMap::new())),
            waiting_reasons: Mutex::new(HashMap::new()),
            retry_not_before: Mutex::new(HashMap::new()),
            ai_concurrency: Arc::new(tokio::sync::Semaphore::new(4)),
            run_pictures: Mutex::new(HashMap::new()),
            active_account_id: Mutex::new(None),
        }
    }

    #[inline]
    fn fault_skip_late_no_hold(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_late_no_hold
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_skip_where_check_after_restart(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_where_check_after_restart
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    /// Records a per-run `Retry-After` backoff deadline (capped at 10 minutes) (X8).
    pub fn set_retry_after(&self, run_id: &str, retry_after_ms: Option<u64>) {
        let mut map = self
            .retry_not_before
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(ms) = retry_after_ms.filter(|&m| m > 0) {
            let clamped = ms.min(600_000);
            map.insert(
                run_id.to_owned(),
                std::time::Instant::now() + std::time::Duration::from_millis(clamped),
            );
        } else {
            map.remove(run_id);
        }
    }

    /// Returns `true` when `run_id` is currently waiting out a server-requested `Retry-After` (X8).
    pub fn is_in_retry_backoff(&self, run_id: &str) -> bool {
        let mut map = self
            .retry_not_before
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match map.get(run_id).copied() {
            Some(until) if std::time::Instant::now() < until => true,
            Some(_) => {
                map.remove(run_id);
                false
            }
            None => false,
        }
    }

    /// Clears all per-run retry deadlines (e.g. when network connectivity returns) so waiting runs
    /// resume immediately regardless of Lawh settings (X8).
    pub fn clear_retry_deadlines(&self) {
        self.retry_not_before
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    fn defer_from_start_outcome(
        &self,
        run_id: &str,
        outcome: &RunsStartOutcome,
    ) -> LoopTickOutcome {
        let reason = match outcome {
            RunsStartOutcome::RetryAskAgain { retry_after_ms } => {
                self.set_retry_after(run_id, *retry_after_ms);
                if retry_after_ms.is_some() {
                    "The server asked to wait before trying again.".to_owned()
                } else {
                    "Could not reach the server; will try again automatically.".to_owned()
                }
            }
            RunsStartOutcome::ReauthRequired => "Sign in to Tamma to continue this run.".to_owned(),
            RunsStartOutcome::SubscriptionRequired => {
                "Your Tamma subscription is required to continue this run.".to_owned()
            }
            RunsStartOutcome::UpgradeRequired426 => {
                "Please update Tamma Desktop to continue this run.".to_owned()
            }
            _ => "Waiting to continue; will try again automatically.".to_owned(),
        };
        self.set_waiting_reason(run_id, Some(reason.clone()));
        LoopTickOutcome::RetryLater { reason }
    }

    fn defer_from_call_outcome(&self, run_id: &str, outcome: &RunsCallOutcome) -> LoopTickOutcome {
        let reason = match outcome {
            RunsCallOutcome::RetryAskAgain { retry_after_ms } => {
                self.set_retry_after(run_id, *retry_after_ms);
                if retry_after_ms.is_some() {
                    "The server asked to wait before trying again.".to_owned()
                } else {
                    "Could not reach the server; will try again automatically.".to_owned()
                }
            }
            RunsCallOutcome::ReauthRequired => "Sign in to Tamma to continue this run.".to_owned(),
            RunsCallOutcome::SubscriptionRequired => {
                "Your Tamma subscription is required to continue this run.".to_owned()
            }
            RunsCallOutcome::UpgradeRequired426 => {
                "Please update Tamma Desktop to continue this run.".to_owned()
            }
            _ => "Waiting to continue; will try again automatically.".to_owned(),
        };
        self.set_waiting_reason(run_id, Some(reason.clone()));
        LoopTickOutcome::RetryLater { reason }
    }

    /// Sets the active Brain account ID for this run loop (X4). When the account changes, clears
    /// the session `where`-checked set so `where` is queried again under the new account.
    pub fn set_active_account_id(&self, account_id: Option<String>) {
        let mut cur = self
            .active_account_id
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if *cur != account_id {
            *cur = account_id;
            self.where_checked_runs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
        }
    }

    fn current_account_id(&self) -> Option<String> {
        // BB9: when a live `dynamic_auth` provider is attached, ALWAYS read the live signed-in
        // identity directly instead of relying on a remembered `active_account_id`.
        if self.client.has_dynamic_auth() {
            return self.client.live_signed_in_identity();
        }
        self.active_account_id
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn is_owned_by_other_account(&self, run_id: &str) -> bool {
        let Some(active) = self.current_account_id() else {
            return false;
        };
        matches!(
            self.wf.blocks_v1_load_run_account(run_id).ok().flatten(),
            Some(owner) if owner != active
        )
    }

    /// Single pre-send ownership + live-identity check called before every server request
    /// (`start`, `where`, `report`, `end`), returning `(expected_seat, active_account)` so
    /// per-send `dynamic_auth` verifies live identity and takes that exact identity's token in
    /// one step without mutating or cloning `self.client` (Z5 & BB9: no identity = no send).
    fn expected_seat_for_run(
        &self,
        run_id: &str,
    ) -> Result<(Option<String>, Option<String>), LoopTickOutcome> {
        let owner = self.wf.blocks_v1_load_run_account(run_id).ok().flatten();
        if self.client.has_dynamic_auth() {
            let Some(live) = self.client.live_signed_in_identity() else {
                let reason = "Sign in to Tamma to continue this run".to_owned();
                self.set_waiting_reason(run_id, Some(reason.clone()));
                return Err(LoopTickOutcome::RetryLater { reason });
            };
            if let Some(ref own) = owner {
                if own != &live {
                    let reason = "This run belongs to another account".to_owned();
                    self.set_waiting_reason(run_id, Some(reason.clone()));
                    return Err(LoopTickOutcome::RetryLater { reason });
                }
            }
            return Ok((Some(live.clone()), Some(live)));
        }
        if self.is_owned_by_other_account(run_id) {
            let reason = "This run belongs to another account".to_owned();
            self.set_waiting_reason(run_id, Some(reason.clone()));
            return Err(LoopTickOutcome::RetryLater { reason });
        }
        let active = self.current_account_id();
        Ok((owner, active))
    }

    /// Returns the current transient wait reason (e.g. network / sign-in / 429) for `run_id`, if any (U3).
    pub fn waiting_reason(&self, run_id: &str) -> Option<String> {
        self.waiting_reasons
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(run_id)
            .cloned()
    }

    fn set_waiting_reason(&self, run_id: &str, reason: Option<String>) {
        let mut map = self
            .waiting_reasons
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match reason.as_deref() {
            Some(r) => {
                map.insert(run_id.to_owned(), r.to_owned());
            }
            None => {
                map.remove(run_id);
            }
        }
        drop(map);
        // BB2: persist waiting_reason in SQLite so `blocks_v1.list`, `blocks_v1.open_card`,
        // and the Desktop window always show why a run is waiting.
        let _ = self
            .wf
            .blocks_v1_set_waiting_reason(run_id, reason.as_deref());
    }

    /// Marks a broken-form run for `SendEnd` + visible `broken_form_ended` card and sends
    /// `POST /v1/runs/end` (U8). If `/end` succeeds, marks the run ended locally; if deferred,
    /// leaves `stopped_by_person = true` so the caretaker retries `/end`.
    async fn finish_broken_form(
        &self,
        run_id: &str,
        computer: &str,
        flow: &str,
        version: &str,
        reason: String,
    ) -> LoopTickOutcome {
        let _ = self
            .wf
            .blocks_v1_mark_broken_form_ended(run_id, computer, flow, version, &reason);
        let (expected_seat, _) = match self.expected_seat_for_run(run_id) {
            Ok(c) => c,
            Err(outcome) => return outcome,
        };
        match self
            .client
            .end_run_for_seat(
                &RunsEndRequest {
                    run_id: run_id.to_owned(),
                },
                expected_seat.as_deref(),
            )
            .await
        {
            RunsCallOutcome::Ok(_) => {
                let _ = self.wf.blocks_v1_on_end_accepted(run_id);
                LoopTickOutcome::Refused { reason }
            }
            RunsCallOutcome::Refused { code, .. } => {
                let cid = self
                    .wf
                    .blocks_v1_record_end_refused_card(
                        run_id,
                        computer,
                        flow,
                        version,
                        &format!(
                            "The server refused to end this run ({code}). The server may not know the run ended here."
                        ),
                        None,
                    )
                    .ok();
                LoopTickOutcome::WaitingForCard { card_id: cid }
            }
            other => self.defer_from_call_outcome(run_id, &other),
        }
    }

    /// Immediately cancels any currently running AI step for `run_id` (U2) and discards any
    /// AI result held behind a `late_no` card (Z2). Safe to call from IPC handlers
    /// (`blocks_v1.stop`, `blocks_v1.late_no`, `blocks_v1.answer`) without waiting on the run
    /// lock or SQLite mutex.
    pub fn cancel_run(&self, run_id: &str) {
        let _ = self.wf.blocks_v1_clear_held_ai_result(run_id);
        if let Some(tok) = self
            .active_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(run_id)
            .cloned()
        {
            tok.cancel();
        }
    }

    fn run_lock(&self, run_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.run_locks.lock().unwrap_or_else(|p| p.into_inner());
        map.entry(run_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn is_where_checked(&self, run_id: &str) -> bool {
        self.where_checked_runs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(run_id)
    }

    fn mark_where_checked(&self, run_id: &str) {
        self.where_checked_runs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(run_id.to_owned());
    }

    /// Starts a new `blocks.v1` run:
    /// 1. Persists `run_id` via `record_start_sent` BEFORE `POST /v1/runs/start`.
    /// 2. Calls `BlocksV1Client::start_run_checked`.
    /// 3. Persists the initial `ServerBlock` and `LocalRunExpectation` in SQLite.
    pub async fn start_run(
        &self,
        req: &RunsStartRequest,
        work_key: &str,
    ) -> Result<LoopTickOutcome, String> {
        let lock = self.run_lock(&req.run_id);
        let _guard = lock.lock().await;

        // Z5, BB9 & BB10: capture the live signed-in identity ONCE with the bound seat and use
        // that exact identity for `save_run_account` and `record_start_sent_with_request_for_account`
        // so a concurrent account switch can never bind the start to a different account.
        let (expected_seat, active_acc) = match self.expected_seat_for_run(&req.run_id) {
            Ok(c) => c,
            Err(outcome) => return Ok(outcome),
        };
        let was_ever_sent = self
            .wf
            .blocks_v1_was_start_ever_sent(&req.run_id)
            .map_err(|e| e.message)?;
        let req_json =
            serde_json::to_string(req).map_err(|e| format!("serialize start request: {e}"))?;
        if let Some(ref acc) = active_acc {
            let _ = self.wf.blocks_v1_save_run_account(&req.run_id, acc);
        }
        let effective_run_id = self
            .wf
            .blocks_v1_record_start_sent_with_request_for_account(
                work_key,
                &req.flow,
                active_acc.as_deref(),
                &req.run_id,
                Some(&req_json),
            )
            .map_err(|e| e.message)?;
        if effective_run_id != req.run_id {
            return Ok(LoopTickOutcome::RetryLater {
                reason: "An unresolved start already exists for this work and flow".to_owned(),
            });
        }

        let mut local = LocalRunExpectation::default();
        if let Some(obj) = req.inputs.as_object() {
            local.run_inputs = obj.clone();
            local.run_input_names = obj.keys().cloned().collect();
        }

        match self
            .client
            .start_run_checked_for_seat(req, was_ever_sent, &mut local, expected_seat.as_deref())
            .await
        {
            Ok((Runs200Answer::Block(wire), fp)) => {
                let blk = server_block_from_wire(&req.computer, &local.run_inputs, &wire)?;
                let exp = expectation_to_persisted(
                    &req.run_id,
                    &req.computer,
                    &blk.flow,
                    &blk.version,
                    Some(&blk),
                    &local,
                    Some(fp),
                )?;
                self.run_pictures
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(req.run_id.clone(), local.picture.clone());
                match self
                    .wf
                    .blocks_v1_save_expectation_and_block(
                        &exp,
                        Some(&blk),
                        self.supported_piece,
                        false,
                        false,
                    )
                    .map_err(|e| e.message)?
                {
                    Ok(_) => {
                        self.mark_where_checked(&req.run_id);
                        Ok(LoopTickOutcome::BlockReady {
                            block_number: blk.number,
                        })
                    }
                    Err((DriverOutcome::ValidationRejected { message, .. }, _)) => Ok(self
                        .finish_broken_form(
                            &req.run_id,
                            &req.computer,
                            &blk.flow,
                            &blk.version,
                            message,
                        )
                        .await),
                    Err((
                        DriverOutcome::WhereBlockNumberMismatch {
                            saved_number,
                            server_number,
                        },
                        card_id,
                    )) => Ok(LoopTickOutcome::MismatchCard {
                        card_id: card_id.unwrap_or_default(),
                        reason: format!(
                            "saved block {saved_number}, server reported block {server_number}"
                        ),
                    }),
                    Err((other, _)) => Ok(LoopTickOutcome::Refused {
                        reason: format!("block initialization blocked: {other:?}"),
                    }),
                }
            }
            Ok((Runs200Answer::Ended(wire), fp)) => {
                let ended = wire
                    .get("ended")
                    .and_then(Value::as_str)
                    .unwrap_or("ended")
                    .to_owned();
                let exp = expectation_to_persisted(
                    &req.run_id,
                    &req.computer,
                    &req.flow,
                    wire.get("version").and_then(Value::as_str).unwrap_or(""),
                    None,
                    &local,
                    Some(fp),
                )?;
                let _ = self
                    .wf
                    .blocks_v1_save_expectation_and_block(
                        &exp,
                        None,
                        self.supported_piece,
                        false,
                        true,
                    )
                    .map_err(|e| e.message)?;
                self.mark_where_checked(&req.run_id);
                Ok(LoopTickOutcome::RunEnded { ended })
            }
            Ok(_) => Ok(LoopTickOutcome::Refused {
                reason: "unexpected answer shape on start".to_owned(),
            }),
            Err(RunsStartCheckedErr::MismatchCard { reason, .. }) => {
                let cid = self
                    .wf
                    .blocks_v1_record_where_mismatch(
                        &req.run_id,
                        &req.computer,
                        &req.flow,
                        "",
                        &reason,
                        None,
                    )
                    .map_err(|e| e.message)?;
                Ok(LoopTickOutcome::MismatchCard {
                    card_id: cid,
                    reason,
                })
            }
            Err(RunsStartCheckedErr::Start(RunsStartOutcome::FallBackToOldWay)) => {
                // X3: final refusal frees the work slot so the caretaker does not resend.
                let _ = self
                    .wf
                    .blocks_v1_clear_sent_start(work_key, &req.flow, &req.run_id);
                let (reason, _, _) =
                    tamma_workflows::Workflows::blocks_v1_refusal_card_copy("legacy_fallback");
                let _ = self.wf.blocks_v1_record_refusal_card_for_code(
                    &req.run_id,
                    &req.computer,
                    &req.flow,
                    "",
                    "legacy_fallback",
                    None,
                );
                Ok(LoopTickOutcome::Refused { reason })
            }
            Err(RunsStartCheckedErr::Start(RunsStartOutcome::Refused { code, .. })) => {
                // X3 / X10: final refusal frees the work slot and maps the server's refusal
                // code to a plain sentence (keeping the raw code in Details).
                let _ = self
                    .wf
                    .blocks_v1_clear_sent_start(work_key, &req.flow, &req.run_id);
                let (reason, _, _) = tamma_workflows::Workflows::blocks_v1_refusal_card_copy(&code);
                let _ = self.wf.blocks_v1_record_refusal_card_for_code(
                    &req.run_id,
                    &req.computer,
                    &req.flow,
                    "",
                    &code,
                    None,
                );
                Ok(LoopTickOutcome::Refused { reason })
            }
            Err(RunsStartCheckedErr::Start(other)) => {
                Ok(self.defer_from_start_outcome(&req.run_id, &other))
            }
        }
    }

    /// Executes one serialized tick for `run_id`:
    /// 1. On a fresh session (after restart), queries `where_is_run_checked` FIRST.
    /// 2. Processes any pending outbound action (`SendEnd`, `HoldForLateNoCard`,
    ///    `SendSavedReport`, `SendStoppedReport`) through `send_report_checked` / `end_run`.
    /// 3. Otherwise steps the active block once through `BlockDriver::step_once_interactive` and
    ///    persists any open flow or app card.
    pub async fn tick_run(
        &self,
        run_id: &str,
        port: &mut DaemonDriverPort,
        old_ai_confirmed_gone: bool,
    ) -> Result<LoopTickOutcome, String> {
        let lock = self.run_lock(run_id);
        let _guard = lock.lock().await;

        // BB6 & BB11: with a saved Stop (`OutboundAction::SendEnd`), send `/end` BEFORE `/where`
        // (and even if no expectation/block was saved, e.g. broken form at start) so no mismatch
        // card ever opens in between.
        let initial_move = self
            .wf
            .blocks_v1_load_move_state(run_id)
            .map_err(|e| e.message)?;
        let initial_outbound = one_move::next_outbound_action(&initial_move);
        if matches!(initial_outbound, OutboundAction::SendEnd) {
            // If an unanswered `run_refused` card is already open (server previously refused
            // `/end`), wait for the person's explicit `"End the run"` click on that card (BB5).
            if let Some(open_cid) = self
                .wf
                .blocks_v1_unanswered_open_card_id(run_id)
                .map_err(|e| e.message)?
            {
                if let Ok(card_val) = self
                    .wf
                    .blocks_v1_get_open_card(serde_json::json!({ "run_id": run_id }))
                {
                    if card_val.pointer("/card/card_kind").and_then(Value::as_str)
                        == Some("run_refused")
                    {
                        return Ok(LoopTickOutcome::WaitingForCard {
                            card_id: Some(open_cid),
                        });
                    }
                }
            }
            let (expected_seat, _) = match self.expected_seat_for_run(run_id) {
                Ok(c) => c,
                Err(outcome) => return Ok(outcome),
            };
            let end_req = RunsEndRequest {
                run_id: run_id.to_owned(),
            };
            match self
                .client
                .end_run_for_seat(&end_req, expected_seat.as_deref())
                .await
            {
                RunsCallOutcome::Ok(v) => {
                    self.wf
                        .blocks_v1_on_end_accepted(run_id)
                        .map_err(|e| e.message)?;
                    let ended = v
                        .get("ended")
                        .and_then(Value::as_str)
                        .unwrap_or("cancelled")
                        .to_owned();
                    return Ok(LoopTickOutcome::RunEnded { ended });
                }
                RunsCallOutcome::Refused { code, .. } => {
                    // BB5: if `/end` is refused, NEVER silently mark the run ended locally;
                    // open an end-refused card saying the server may not know so the person can
                    // choose `"End the run"`.
                    let exp_opt = self.wf.blocks_v1_load_expectation(run_id).ok().flatten();
                    let comp = exp_opt
                        .as_ref()
                        .map(|e| e.computer.as_str())
                        .unwrap_or("desktop");
                    let fl = exp_opt.as_ref().map(|e| e.flow.as_str()).unwrap_or("");
                    let ver = exp_opt.as_ref().map(|e| e.version.as_str()).unwrap_or("");
                    let blk_json = exp_opt.as_ref().and_then(|e| e.current_block_json.clone());
                    let cid = self
                        .wf
                        .blocks_v1_record_end_refused_card(
                            run_id,
                            comp,
                            fl,
                            ver,
                            &format!(
                                "The server refused to end this run ({code}). The server may not know the run ended here."
                            ),
                            blk_json,
                        )
                        .map_err(|e| e.message)?;
                    return Ok(LoopTickOutcome::WaitingForCard { card_id: Some(cid) });
                }
                other => {
                    return Ok(self.defer_from_call_outcome(run_id, &other));
                }
            }
        }

        let mut persisted_exp = self
            .wf
            .blocks_v1_load_expectation(run_id)
            .map_err(|e| e.message)?
            .ok_or_else(|| format!("no persisted expectation for run `{run_id}`"))?;
        let mut local = expectation_from_persisted(&persisted_exp);
        if let Some(saved_pic) = self
            .run_pictures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(run_id)
            .cloned()
        {
            local.picture = saved_pic;
        }

        // X1, X2, Z3 & Z6: check the open-card waiting gate BEFORE `/where` so an unanswered
        // mismatch/refusal/question card is never replaced at every sweep, while `SendEnd` and
        // `SendStoppedReport` always proceed.
        if !matches!(
            initial_outbound,
            OutboundAction::SendEnd | OutboundAction::SendStoppedReport
        ) && !self.fault_skip_late_no_hold()
        {
            if let Some(open_cid) = self
                .wf
                .blocks_v1_unanswered_open_card_id(run_id)
                .map_err(|e| e.message)?
            {
                return Ok(LoopTickOutcome::WaitingForCard {
                    card_id: Some(open_cid),
                });
            }
        }

        // 1. After a restart (fresh `BlocksV1RunLoop` instance), ALWAYS check `where` first,
        // passing any saved pending report so counter resets from an already-accepted report are
        // validated and applied identically to 409 recovery (U5).
        if !self.is_where_checked(run_id) && !self.fault_skip_where_check_after_restart() {
            let (expected_seat, _) = match self.expected_seat_for_run(run_id) {
                Ok(c) => c,
                Err(outcome) => return Ok(outcome),
            };
            let where_req = RunsWhereRequest {
                run_id: run_id.to_owned(),
            };
            let move_before_where = self
                .wf
                .blocks_v1_load_move_state(run_id)
                .map_err(|e| e.message)?;
            let pending_report_req: Option<RunsReportRequest> = move_before_where
                .pending_report
                .as_deref()
                .and_then(|raw| serde_json::from_str::<RunsReportRequest>(raw).ok());
            match self
                .client
                .where_is_run_checked_with_pending_report_for_seat(
                    &where_req,
                    &mut local,
                    pending_report_req.as_ref(),
                    expected_seat.as_deref(),
                )
                .await
            {
                CheckedServerOutcome::Accepted {
                    answer: Runs200Answer::Ended(wire),
                    raw_fingerprint,
                } => {
                    let ended = wire
                        .get("ended")
                        .and_then(Value::as_str)
                        .unwrap_or("ended")
                        .to_owned();
                    let next_exp = expectation_to_persisted(
                        run_id,
                        &persisted_exp.computer,
                        &persisted_exp.flow,
                        &persisted_exp.version,
                        None,
                        &local,
                        Some(raw_fingerprint),
                    )?;
                    let _ = self
                        .wf
                        .blocks_v1_save_expectation_and_block(
                            &next_exp,
                            None,
                            self.supported_piece,
                            true,
                            true,
                        )
                        .map_err(|e| e.message)?;
                    self.mark_where_checked(run_id);
                    return Ok(LoopTickOutcome::RunEnded { ended });
                }
                CheckedServerOutcome::Accepted {
                    answer: Runs200Answer::Block(wire),
                    raw_fingerprint,
                } => {
                    let blk =
                        server_block_from_wire(&persisted_exp.computer, &local.run_inputs, &wire)?;
                    let next_exp = expectation_to_persisted(
                        run_id,
                        &persisted_exp.computer,
                        &blk.flow,
                        &blk.version,
                        Some(&blk),
                        &local,
                        Some(raw_fingerprint),
                    )?;
                    self.run_pictures
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(run_id.to_owned(), local.picture.clone());
                    // If a saved pending report exists for an earlier block number (`< blk.number`),
                    // the server already accepted that report before the restart — clear it
                    // atomically with block initialization so we never resend an accepted report.
                    let move_before_where = self
                        .wf
                        .blocks_v1_load_move_state(run_id)
                        .map_err(|e| e.message)?;
                    let where_advanced_past_pending_report = move_before_where
                        .pending_report
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .and_then(|v| v.get("number").and_then(Value::as_u64))
                        .is_some_and(|pending_num| pending_num < blk.number);
                    match self
                        .wf
                        .blocks_v1_save_expectation_and_block(
                            &next_exp,
                            Some(&blk),
                            self.supported_piece,
                            where_advanced_past_pending_report,
                            false,
                        )
                        .map_err(|e| e.message)?
                    {
                        Ok(_) => {
                            persisted_exp = next_exp;
                            self.mark_where_checked(run_id);
                        }
                        Err((
                            DriverOutcome::WhereBlockNumberMismatch {
                                saved_number,
                                server_number,
                            },
                            card_id,
                        )) => {
                            return Ok(LoopTickOutcome::MismatchCard {
                                card_id: card_id.unwrap_or_default(),
                                reason: format!(
                                    "saved block {saved_number}, server reported block {server_number}"
                                ),
                            });
                        }
                        Err((DriverOutcome::ValidationRejected { message, .. }, _)) => {
                            return Ok(self
                                .finish_broken_form(
                                    run_id,
                                    &persisted_exp.computer,
                                    &blk.flow,
                                    &blk.version,
                                    message,
                                )
                                .await);
                        }
                        Err((other, _)) => {
                            return Ok(LoopTickOutcome::Refused {
                                reason: format!("where block rejected: {other:?}"),
                            });
                        }
                    }
                }
                CheckedServerOutcome::MismatchCard { reason, .. } => {
                    let cid = self
                        .wf
                        .blocks_v1_record_where_mismatch(
                            run_id,
                            &persisted_exp.computer,
                            &persisted_exp.flow,
                            &persisted_exp.version,
                            &reason,
                            persisted_exp.current_block_json.clone(),
                        )
                        .map_err(|e| e.message)?;
                    return Ok(LoopTickOutcome::MismatchCard {
                        card_id: cid,
                        reason,
                    });
                }
                CheckedServerOutcome::Call(RunsCallOutcome::UnknownRun) => {
                    let cid = self
                        .wf
                        .blocks_v1_record_refusal_card_for_code(
                            run_id,
                            &persisted_exp.computer,
                            &persisted_exp.flow,
                            &persisted_exp.version,
                            "unknown_run",
                            persisted_exp.current_block_json.clone(),
                        )
                        .map_err(|e| e.message)?;
                    return Ok(LoopTickOutcome::WaitingForCard { card_id: Some(cid) });
                }
                CheckedServerOutcome::Call(RunsCallOutcome::Refused { code, .. }) => {
                    let cid = self
                        .wf
                        .blocks_v1_record_refusal_card_for_code(
                            run_id,
                            &persisted_exp.computer,
                            &persisted_exp.flow,
                            &persisted_exp.version,
                            &code,
                            persisted_exp.current_block_json.clone(),
                        )
                        .map_err(|e| e.message)?;
                    return Ok(LoopTickOutcome::WaitingForCard { card_id: Some(cid) });
                }
                CheckedServerOutcome::Call(other) => {
                    return Ok(self.defer_from_call_outcome(run_id, &other));
                }
                CheckedServerOutcome::Accepted { .. }
                | CheckedServerOutcome::RecoveredFromWhere { .. } => {
                    return Ok(LoopTickOutcome::Refused {
                        reason: "unexpected answer shape on where".to_owned(),
                    });
                }
            }
        }

        // 2. Check outbound action (`SendEnd`, `HoldForLateNoCard`, `SendSavedReport`, `SendStoppedReport`).
        let move_st = self
            .wf
            .blocks_v1_load_move_state(run_id)
            .map_err(|e| e.message)?;
        let outbound = one_move::next_outbound_action(&move_st);

        // X1, X2 & Z3: an unanswered open card means waiting — unless the person explicitly
        // pressed Stop (`SendEnd`) or Late-No "Stop it" (`SendStoppedReport`), do NOT replace
        // the open card, do NOT resend a refused report, and do NOT start another AI turn!
        if !matches!(
            outbound,
            OutboundAction::SendEnd | OutboundAction::SendStoppedReport
        ) && !self.fault_skip_late_no_hold()
        {
            if let Some(open_cid) = self
                .wf
                .blocks_v1_unanswered_open_card_id(run_id)
                .map_err(|e| e.message)?
            {
                return Ok(LoopTickOutcome::WaitingForCard {
                    card_id: Some(open_cid),
                });
            }
        }

        match outbound {
            OutboundAction::SendEnd => {
                let (expected_seat, _) = match self.expected_seat_for_run(run_id) {
                    Ok(c) => c,
                    Err(outcome) => return Ok(outcome),
                };
                let end_req = RunsEndRequest {
                    run_id: run_id.to_owned(),
                };
                match self
                    .client
                    .end_run_for_seat(&end_req, expected_seat.as_deref())
                    .await
                {
                    RunsCallOutcome::Ok(v) => {
                        self.wf
                            .blocks_v1_on_end_accepted(run_id)
                            .map_err(|e| e.message)?;
                        let ended = v
                            .get("ended")
                            .and_then(Value::as_str)
                            .unwrap_or("cancelled")
                            .to_owned();
                        return Ok(LoopTickOutcome::RunEnded { ended });
                    }
                    RunsCallOutcome::Refused { code, .. } => {
                        let cid = self
                            .wf
                            .blocks_v1_record_end_refused_card(
                                run_id,
                                &persisted_exp.computer,
                                &persisted_exp.flow,
                                &persisted_exp.version,
                                &format!(
                                    "The server refused to end this run ({code}). The server may not know the run ended here."
                                ),
                                persisted_exp.current_block_json.clone(),
                            )
                            .map_err(|e| e.message)?;
                        return Ok(LoopTickOutcome::WaitingForCard { card_id: Some(cid) });
                    }
                    other => {
                        return Ok(self.defer_from_call_outcome(run_id, &other));
                    }
                }
            }
            OutboundAction::HoldForLateNoCard => {
                if !self.fault_skip_late_no_hold() {
                    return Ok(LoopTickOutcome::WaitingForCard { card_id: None });
                }
            }
            OutboundAction::SendSavedReport(_) | OutboundAction::SendStoppedReport => {
                let (expected_seat, _) = match self.expected_seat_for_run(run_id) {
                    Ok(c) => c,
                    Err(outcome) => return Ok(outcome),
                };
                let block_id = persisted_exp
                    .current_block_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<ServerBlock>(s).ok())
                    .and_then(|b| {
                        b.definition
                            .get("stage_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "block".to_owned());
                let Some(report_json) = self
                    .wf
                    .blocks_v1_mark_report_in_flight(run_id, &block_id)
                    .map_err(|e| e.message)?
                else {
                    return Ok(LoopTickOutcome::WaitingForCard { card_id: None });
                };
                let report_req: RunsReportRequest = serde_json::from_str(&report_json)
                    .map_err(|e| format!("corrupt saved report JSON: {e}"))?;
                // BB5: check the actual report payload sent over the wire (`report_req.result`),
                // not the outbound variant, so a refused non-`stopped` report after "Stop it"
                // sends the newly rewritten `stopped` report next instead of skipping straight to `/end`.
                let is_stopped_report = report_req.result == "stopped";
                match self
                    .client
                    .send_report_checked_guarded_for_seat(
                        &report_req,
                        &mut local,
                        expected_seat.as_deref(),
                        || !self.is_owned_by_other_account(run_id),
                    )
                    .await
                {
                    CheckedServerOutcome::Accepted {
                        answer: Runs200Answer::Block(wire),
                        raw_fingerprint,
                    }
                    | CheckedServerOutcome::RecoveredFromWhere {
                        answer: Runs200Answer::Block(wire),
                        raw_fingerprint,
                        ..
                    } => {
                        let next_blk = server_block_from_wire(
                            &persisted_exp.computer,
                            &local.run_inputs,
                            &wire,
                        )?;
                        let next_exp = expectation_to_persisted(
                            run_id,
                            &persisted_exp.computer,
                            &next_blk.flow,
                            &next_blk.version,
                            Some(&next_blk),
                            &local,
                            Some(raw_fingerprint),
                        )?;
                        self.run_pictures
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(run_id.to_owned(), local.picture.clone());
                        match self
                            .wf
                            .blocks_v1_save_expectation_and_block(
                                &next_exp,
                                Some(&next_blk),
                                self.supported_piece,
                                true,
                                false,
                            )
                            .map_err(|e| e.message)?
                        {
                            Ok(_) => {
                                return Ok(LoopTickOutcome::BlockReady {
                                    block_number: next_blk.number,
                                });
                            }
                            Err((
                                DriverOutcome::WhereBlockNumberMismatch {
                                    saved_number,
                                    server_number,
                                },
                                card_id,
                            )) => {
                                return Ok(LoopTickOutcome::MismatchCard {
                                    card_id: card_id.unwrap_or_default(),
                                    reason: format!(
                                        "saved block {saved_number}, server reported block {server_number}"
                                    ),
                                });
                            }
                            Err((DriverOutcome::ValidationRejected { message, .. }, _)) => {
                                return Ok(self
                                    .finish_broken_form(
                                        run_id,
                                        &persisted_exp.computer,
                                        &next_blk.flow,
                                        &next_blk.version,
                                        message,
                                    )
                                    .await);
                            }
                            Err((other, _)) => {
                                return Ok(LoopTickOutcome::Refused {
                                    reason: format!("next block rejected: {other:?}"),
                                });
                            }
                        }
                    }
                    CheckedServerOutcome::Accepted {
                        answer: Runs200Answer::Ended(wire),
                        raw_fingerprint,
                    }
                    | CheckedServerOutcome::RecoveredFromWhere {
                        answer: Runs200Answer::Ended(wire),
                        raw_fingerprint,
                        ..
                    } => {
                        let ended = wire
                            .get("ended")
                            .and_then(Value::as_str)
                            .unwrap_or("completed")
                            .to_owned();
                        let next_exp = expectation_to_persisted(
                            run_id,
                            &persisted_exp.computer,
                            &persisted_exp.flow,
                            &persisted_exp.version,
                            None,
                            &local,
                            Some(raw_fingerprint),
                        )?;
                        let _ = self
                            .wf
                            .blocks_v1_save_expectation_and_block(
                                &next_exp,
                                None,
                                self.supported_piece,
                                true,
                                true,
                            )
                            .map_err(|e| e.message)?;
                        return Ok(LoopTickOutcome::RunEnded { ended });
                    }
                    CheckedServerOutcome::MismatchCard { reason, .. } => {
                        let cid = self
                            .wf
                            .blocks_v1_record_where_mismatch(
                                run_id,
                                &persisted_exp.computer,
                                &persisted_exp.flow,
                                &persisted_exp.version,
                                &reason,
                                persisted_exp.current_block_json.clone(),
                            )
                            .map_err(|e| e.message)?;
                        return Ok(LoopTickOutcome::MismatchCard {
                            card_id: cid,
                            reason,
                        });
                    }
                    CheckedServerOutcome::Call(RunsCallOutcome::UnknownRun) => {
                        let cid = self
                            .wf
                            .blocks_v1_record_refusal_card_for_code(
                                run_id,
                                &persisted_exp.computer,
                                &persisted_exp.flow,
                                &persisted_exp.version,
                                "unknown_run",
                                persisted_exp.current_block_json.clone(),
                            )
                            .map_err(|e| e.message)?;
                        return Ok(LoopTickOutcome::WaitingForCard { card_id: Some(cid) });
                    }
                    CheckedServerOutcome::Call(RunsCallOutcome::Refused { code, .. }) => {
                        self.wf
                            .blocks_v1_on_report_clearly_refused(run_id)
                            .map_err(|e| e.message)?;
                        let move_after_refusal = self
                            .wf
                            .blocks_v1_load_move_state(run_id)
                            .map_err(|e| e.message)?;
                        // BB5: when a non-`stopped` report is refused after Late-No "Stop it"
                        // (so `on_report_clearly_refused` prepared `result: "stopped"`), do NOT
                        // mark the run ended locally yet — let the next tick send `stopped`!
                        if !is_stopped_report && move_after_refusal.late_no_stop_pressed {
                            return Ok(LoopTickOutcome::ReportSaved {
                                result: "stopped".to_owned(),
                            });
                        }
                        // BB5: when the `stopped` report itself is refused, fall back to
                        // `POST /v1/runs/end`; mark ended locally ONLY after an answer, or on
                        // the person's explicit `"End the run"` click on a card that says the
                        // server may not know it.
                        if is_stopped_report || move_after_refusal.stopped_by_person {
                            let _ = self
                                .wf
                                .blocks_v1_stop(serde_json::json!({ "run_id": run_id }));
                            let (end_seat, _) = match self.expected_seat_for_run(run_id) {
                                Ok(c) => c,
                                Err(outcome) => return Ok(outcome),
                            };
                            match self
                                .client
                                .end_run_for_seat(
                                    &RunsEndRequest {
                                        run_id: run_id.to_owned(),
                                    },
                                    end_seat.as_deref(),
                                )
                                .await
                            {
                                RunsCallOutcome::Ok(v) => {
                                    self.wf
                                        .blocks_v1_on_end_accepted(run_id)
                                        .map_err(|e| e.message)?;
                                    let ended = v
                                        .get("ended")
                                        .and_then(Value::as_str)
                                        .unwrap_or("stopped")
                                        .to_owned();
                                    return Ok(LoopTickOutcome::RunEnded { ended });
                                }
                                RunsCallOutcome::Refused { code: end_code, .. } => {
                                    let cid = self
                                        .wf
                                        .blocks_v1_record_end_refused_card(
                                            run_id,
                                            &persisted_exp.computer,
                                            &persisted_exp.flow,
                                            &persisted_exp.version,
                                            &format!(
                                                "The server refused to end this run ({end_code}). The server may not know the run ended here."
                                            ),
                                            persisted_exp.current_block_json.clone(),
                                        )
                                        .map_err(|e| e.message)?;
                                    return Ok(LoopTickOutcome::WaitingForCard {
                                        card_id: Some(cid),
                                    });
                                }
                                other => {
                                    return Ok(self.defer_from_call_outcome(run_id, &other));
                                }
                            }
                        }
                        let _ = self.wf.blocks_v1_record_refusal_card_for_code(
                            run_id,
                            &persisted_exp.computer,
                            &persisted_exp.flow,
                            &persisted_exp.version,
                            &code,
                            persisted_exp.current_block_json.clone(),
                        );
                        return Ok(LoopTickOutcome::Refused { reason: code });
                    }
                    CheckedServerOutcome::Call(
                        other @ (RunsCallOutcome::UpgradeRequired426
                        | RunsCallOutcome::ReauthRequired
                        | RunsCallOutcome::SubscriptionRequired),
                    ) => {
                        // X7: 426, signed-out/401, and 403 mean the report was SURELY NOT taken;
                        // clear the pre-send `report_in_flight` / `report_may_be_out_block`
                        // markers while keeping `pending_report`, so a late-no returns directly to
                        // the question without an untrue "report may be out" card.
                        self.wf
                            .blocks_v1_on_report_clearly_refused(run_id)
                            .map_err(|e| e.message)?;
                        return Ok(self.defer_from_call_outcome(run_id, &other));
                    }
                    CheckedServerOutcome::Call(other) => {
                        self.wf
                            .blocks_v1_on_report_uncertain_reply(run_id)
                            .map_err(|e| e.message)?;
                        return Ok(self.defer_from_call_outcome(run_id, &other));
                    }
                    CheckedServerOutcome::Accepted { .. }
                    | CheckedServerOutcome::RecoveredFromWhere { .. } => {
                        return Ok(LoopTickOutcome::Refused {
                            reason: "unexpected answer shape on report".to_owned(),
                        });
                    }
                }
            }
            OutboundAction::None => {}
        }

        // 3. Step the active block once through 3-phase unlocked AI execution (U2) and real
        // process verification (U4).
        let Some(raw_blk) = persisted_exp.current_block_json.as_deref() else {
            return Ok(LoopTickOutcome::Refused {
                reason: "no active block persisted for run".to_owned(),
            });
        };
        let block: ServerBlock =
            serde_json::from_str(raw_blk).map_err(|e| format!("corrupt saved block: {e}"))?;
        let tracked = port.effective_tracked_files(run_id, &block.definition);
        let run_folder = port.run_folder(run_id, &block);
        // V1: capture pre-run file baselines ONCE before the first step (whole run folder when
        // available) and seal so subsequent ticks never capture post-step changes as baselines.
        self.wf
            .blocks_v1_capture_file_baselines_once(run_id, run_folder.as_deref(), &tracked)
            .map_err(|e| e.message)?;

        // Z2 & BB4: if an AI step finished while a `late_no` hold card was open and the person has
        // now clicked "Let it finish" (clearing `late_no_hold`), commit that exact persisted held
        // result from SQLite without starting the AI a second time (survives daemon restarts).
        let move_before_held = self
            .wf
            .blocks_v1_load_move_state(run_id)
            .map_err(|e| e.message)?;
        let held_ready = if !move_before_held.late_no_hold
            && !move_before_held.stopped_by_person
            && !move_before_held.late_no_stop_pressed
        {
            self.wf
                .blocks_v1_load_held_ai_result(run_id)
                .map_err(|e| e.message)?
        } else {
            None
        };
        let (outcome, persisted_card_id) = if let Some(held) = held_ready {
            let mut tracked_after = port.effective_tracked_files(run_id, &block.definition);
            for p in &held.existing_before {
                if !tracked_after.contains(p) {
                    tracked_after.push(p.clone());
                }
            }
            #[cfg(any(test, feature = "test-fixtures"))]
            let (finish_outcome, finish_card_id) = self
                .wf
                .blocks_v1_finish_ai_step_with_faults(
                    &block,
                    &held.prepared,
                    held.reply,
                    held.chosen_opt,
                    held.author_record,
                    &tracked_after,
                    self.supported_piece,
                    self.faults,
                )
                .map_err(|e| e.message)?;
            #[cfg(not(any(test, feature = "test-fixtures")))]
            let (finish_outcome, finish_card_id) = self
                .wf
                .blocks_v1_finish_ai_step(
                    &block,
                    &held.prepared,
                    held.reply,
                    held.chosen_opt,
                    held.author_record,
                    &tracked_after,
                    self.supported_piece,
                )
                .map_err(|e| e.message)?;
            if !matches!(
                finish_outcome,
                DriverOutcome::ResultIgnoredAfterWithdrawal { .. }
            ) {
                for path in &held.existing_before {
                    let p = Path::new(path);
                    let parent_exists = p
                        .parent()
                        .is_none_or(|dir| dir.as_os_str().is_empty() || dir.is_dir());
                    if !p.exists() && parent_exists {
                        let _ = self.wf.blocks_v1_record_deleted_file(
                            run_id,
                            &held.prepared.canonical_step,
                            path,
                        );
                    }
                }
            }
            (finish_outcome, finish_card_id)
        } else {
            // Y5: if the person clicked `"Try again"` on a `before_ai_start` card for an unproven
            // CLI version, run the short contract trial outside the SQLite lock before Phase 1.
            {
                let exec_arc = port.executor_arc();
                let rid_trial = run_id.to_owned();
                let _ = tokio::task::spawn_blocking(move || {
                    let mut exec = exec_arc.lock().unwrap_or_else(|p| p.into_inner());
                    exec.run_pending_program_trial_if_requested(&rid_trial);
                })
                .await;
            }

            // U4: verify any unfinished AI starts via saved PID + start time before deciding
            // whether the old AI is confirmed gone.
            let effective_old_ai_gone = if old_ai_confirmed_gone {
                true
            } else {
                self.wf
                    .blocks_v1_confirm_old_ai_gone(run_id, self.process_control.as_ref())
                    .map_err(|e| e.message)?
            };

            // U2 (#3): register the per-run CancellationToken BEFORE Phase 1 so a Stop arriving
            // between Phase 1 and Phase 2 is never missed.
            let cancel = CancellationToken::new();
            self.active_cancels
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(run_id.to_owned(), cancel.clone());
            let _cancel_guard = ActiveCancelGuard {
                map: self.active_cancels.clone(),
                run_id: run_id.to_owned(),
            };

            #[cfg(any(test, feature = "test-fixtures"))]
            let prep_res = self
                .wf
                .blocks_v1_prepare_step_with_faults(
                    &block,
                    port,
                    &tracked,
                    self.supported_piece,
                    self.faults,
                    true,
                    effective_old_ai_gone,
                )
                .map_err(|e| e.message)?;
            #[cfg(not(any(test, feature = "test-fixtures")))]
            let prep_res = self
                .wf
                .blocks_v1_prepare_step(
                    &block,
                    port,
                    &tracked,
                    self.supported_piece,
                    true,
                    effective_old_ai_gone,
                )
                .map_err(|e| e.message)?;
            match prep_res {
                PreparedBlockStep::Completed(out, cid) => (out, cid),
                PreparedBlockStep::RunAi(prepared) => {
                    // Snapshot which tracked files exist on disk BEFORE the AI runs so any file
                    // deleted by this step can be recorded after Phase 3 accepts the result (U1/T2).
                    let existing_before: Vec<String> = tracked
                        .iter()
                        .filter(|p| Path::new(p).exists())
                        .cloned()
                        .collect();

                    // W7: re-check cancellation, persisted stop, AND persisted late-no hold right
                    // before launching Phase 2 AI.
                    let move_before_launch = self
                        .wf
                        .blocks_v1_load_move_state(run_id)
                        .map_err(|e| e.message)?;
                    let stopped_before_launch = cancel.is_cancelled()
                        || move_before_launch.stopped_by_person
                        || (move_before_launch.late_no_hold && !self.fault_skip_late_no_hold());

                    let spawned_pid: Arc<Mutex<Option<(u32, u64)>>> = Arc::new(Mutex::new(None));
                    let pid_save_failed = Arc::new(AtomicBool::new(false));
                    let (reply, chosen_opt, author_record, worker_process_still_alive) =
                        if stopped_before_launch {
                            (
                                AiStepReply::Failed {
                                    maybe_text: Some("stopped before AI launch".to_owned()),
                                },
                                None,
                                None,
                                false,
                            )
                        } else {
                            // X5: bound concurrent AI steps across runs while letting other runs
                            // advance independently.
                            let _ai_permit = self
                                .ai_concurrency
                                .acquire()
                                .await
                                .map_err(|e| format!("ai concurrency semaphore closed: {e}"))?;
                            // Phase 2 (U2): run the AI on its own blocking thread with NO SQLite lock held!
                            let exec_arc = port.executor_arc();
                            let wf_for_pid = self.wf.clone();
                            let start_id_for_pid = prepared.start_id.clone();
                            let spawned_pid_cb = spawned_pid.clone();
                            let pid_save_failed_cb = pid_save_failed.clone();
                            let stage_for_ai = prepared.cleaned_stage.clone();
                            let brief_for_ai = prepared.scrubbed_brief.clone();
                            let reads_for_ai = prepared.review_reads.clone();
                            let cancel_for_ai = cancel.clone();
                            let cancel_for_pid = cancel.clone();
                            match tokio::task::spawn_blocking(move || {
                                let on_pid: Arc<dyn Fn(u32, u64) + Send + Sync> =
                                    Arc::new(move |pid: u32, start_time: u64| {
                                        *spawned_pid_cb.lock().unwrap_or_else(|p| p.into_inner()) =
                                            Some((pid, start_time));
                                        // W10: if saving the process record fails, stop the AI
                                        // immediately so the step counts as not started.
                                        if let Err(err) = wf_for_pid
                                            .blocks_v1_record_ai_start_process(
                                                &start_id_for_pid,
                                                pid,
                                                start_time,
                                            )
                                        {
                                            tracing::warn!(
                                                start_id = %start_id_for_pid,
                                                error = %err.message,
                                                "blocks.v1 failed to persist AI process record; stopping AI"
                                            );
                                            pid_save_failed_cb.store(true, Ordering::SeqCst);
                                            cancel_for_pid.cancel();
                                        }
                                    });
                                let mut exec = exec_arc.lock().unwrap_or_else(|p| p.into_inner());
                                let (r, opt) = exec.run_task_cancellable(
                                    &stage_for_ai,
                                    &brief_for_ai,
                                    &reads_for_ai,
                                    cancel_for_ai,
                                    on_pid,
                                );
                                let author = exec.take_pending_author_record();
                                (r, opt, author)
                            })
                            .await
                            {
                                Ok((r, opt, author)) => (r, opt, author, false),
                                Err(join_err) => {
                                    // CC12: cancel and ensure any spawned AI process group has
                                    // fully exited before a next try can begin.
                                    cancel.cancel();
                                    let mut still_alive = false;
                                    if let Some((pid, start_time)) =
                                        *spawned_pid.lock().unwrap_or_else(|p| p.into_inner())
                                    {
                                        if pid > 0 && pid != std::process::id() {
                                            let needs_kill = !self
                                                .process_control
                                                .seen(pid)
                                                .gone_for(start_time)
                                                || self.process_control.group_alive(pid)
                                                    == Some(true);
                                            if needs_kill {
                                                if self
                                                    .process_control
                                                    .group_started_since(pid, start_time)
                                                    != Some(false)
                                                {
                                                    let _ = self
                                                        .process_control
                                                        .signal_group(pid, Signal::Term);
                                                    if !self.process_control.wait_group_gone(
                                                        pid,
                                                        Duration::from_millis(500),
                                                    ) {
                                                        let _ = self
                                                            .process_control
                                                            .signal_group(pid, Signal::Kill);
                                                        let _ =
                                                            self.process_control.wait_group_gone(
                                                                pid,
                                                                Duration::from_secs(2),
                                                            );
                                                    }
                                                }
                                                if !self
                                                    .process_control
                                                    .seen(pid)
                                                    .gone_for(start_time)
                                                {
                                                    let _ = self.process_control.signal(
                                                        Target { pid, group: false },
                                                        start_time,
                                                        Signal::Kill,
                                                    );
                                                    let _ = self.process_control.wait_gone(
                                                        pid,
                                                        start_time,
                                                        Duration::from_secs(2),
                                                    );
                                                }
                                            }
                                            #[cfg(unix)]
                                            let group_not_confirmed_gone =
                                                self.process_control.group_alive(pid)
                                                    != Some(false);
                                            #[cfg(not(unix))]
                                            let group_not_confirmed_gone = false;
                                            still_alive = !self
                                                .process_control
                                                .seen(pid)
                                                .gone_for(start_time)
                                                || group_not_confirmed_gone;
                                        }
                                    }
                                    // CC10: log cleaned crash detail locally; send ONLY the single
                                    // fixed sentence to the card and next brief.
                                    let raw_err = format!("{join_err}");
                                    let privs = self.wf.blocks_v1_private_values();
                                    let cleaned_detail = safety::scan_and_clean(&raw_err, &privs)
                                        .map(|c| c.text)
                                        .unwrap_or_else(|_| "worker panic".to_owned());
                                    tracing::warn!(
                                        run_id = %run_id,
                                        detail = %cleaned_detail,
                                        "blocks.v1 AI worker panicked"
                                    );
                                    (
                                        AiStepReply::Failed {
                                            maybe_text: Some("The AI's work broke off.".to_owned()),
                                        },
                                        None,
                                        None,
                                        still_alive,
                                    )
                                }
                            }
                        };

                    // W10: if persisting `(pid, start_time)` failed, stop any spawned AI process
                    // group and treat the step as NOT started (do not accept output or consume a
                    // try). Close the start row only when the process group is confirmed gone.
                    if pid_save_failed.load(Ordering::SeqCst) {
                        cancel.cancel();
                        let mut still_alive = false;
                        if let Some((pid, start_time)) =
                            *spawned_pid.lock().unwrap_or_else(|p| p.into_inner())
                        {
                            if pid > 0 && pid != std::process::id() {
                                let needs_kill =
                                    !self.process_control.seen(pid).gone_for(start_time)
                                        || self.process_control.group_alive(pid) == Some(true);
                                if needs_kill {
                                    if self.process_control.group_started_since(pid, start_time)
                                        != Some(false)
                                    {
                                        let _ =
                                            self.process_control.signal_group(pid, Signal::Term);
                                        if !self
                                            .process_control
                                            .wait_group_gone(pid, Duration::from_millis(500))
                                        {
                                            let _ = self
                                                .process_control
                                                .signal_group(pid, Signal::Kill);
                                            let _ = self
                                                .process_control
                                                .wait_group_gone(pid, Duration::from_secs(2));
                                        }
                                    }
                                    if !self.process_control.seen(pid).gone_for(start_time) {
                                        let _ = self.process_control.signal(
                                            Target { pid, group: false },
                                            start_time,
                                            Signal::Kill,
                                        );
                                        let _ = self.process_control.wait_gone(
                                            pid,
                                            start_time,
                                            Duration::from_secs(2),
                                        );
                                    }
                                }
                                #[cfg(unix)]
                                let group_not_confirmed_gone =
                                    self.process_control.group_alive(pid) != Some(false);
                                #[cfg(not(unix))]
                                let group_not_confirmed_gone = false;
                                still_alive = !self.process_control.seen(pid).gone_for(start_time)
                                    || group_not_confirmed_gone;
                            }
                        }
                        if !still_alive {
                            let _ = self.wf.blocks_v1_mark_ai_start_finished(&prepared.start_id);
                        }
                        return Ok(LoopTickOutcome::WaitingForCard { card_id: None });
                    }

                    // CC12: if the crashed worker's AI process group could not be confirmed gone,
                    // leave the AI start open so `old_ai_running` blocks any next try.
                    if worker_process_still_alive {
                        return Ok(LoopTickOutcome::WaitingForCard { card_id: None });
                    }

                    // Z2 & BB4: atomically check `late_no_hold && !stopped_by_person &&
                    // !late_no_stop_pressed` and persist the scrubbed held AI result inside ONE
                    // `IMMEDIATE` transaction so a concurrent Stop can never be overwritten.
                    if !stopped_before_launch {
                        let held_candidate =
                            tamma_workflows::blocks_v1::service_ipc::PersistedHeldAiResult {
                                prepared: prepared.clone(),
                                reply: reply.clone(),
                                chosen_opt: chosen_opt.clone(),
                                author_record: author_record.clone(),
                                existing_before: existing_before.clone(),
                            };
                        if !self.fault_skip_late_no_hold()
                            && self
                                .wf
                                .blocks_v1_save_held_ai_result_if_held(run_id, &held_candidate)
                                .map_err(|e| e.message)?
                        {
                            let open_cid = self
                                .wf
                                .blocks_v1_unanswered_open_card_id(run_id)
                                .ok()
                                .flatten();
                            return Ok(LoopTickOutcome::WaitingForCard { card_id: open_cid });
                        }
                    }

                    let mut tracked_after = port.effective_tracked_files(run_id, &block.definition);
                    for p in &existing_before {
                        if !tracked_after.contains(p) {
                            tracked_after.push(p.clone());
                        }
                    }

                    // Phase 3 (U2): re-acquire SQLite briefly to verify no stop/withdrawal/message/
                    // block move occurred while the AI ran, and commit the result atomically.
                    #[cfg(any(test, feature = "test-fixtures"))]
                    let (finish_outcome, finish_card_id) = self
                        .wf
                        .blocks_v1_finish_ai_step_with_faults(
                            &block,
                            &prepared,
                            reply,
                            chosen_opt,
                            author_record,
                            &tracked_after,
                            self.supported_piece,
                            self.faults,
                        )
                        .map_err(|e| e.message)?;
                    #[cfg(not(any(test, feature = "test-fixtures")))]
                    let (finish_outcome, finish_card_id) = self
                        .wf
                        .blocks_v1_finish_ai_step(
                            &block,
                            &prepared,
                            reply,
                            chosen_opt,
                            author_record,
                            &tracked_after,
                            self.supported_piece,
                        )
                        .map_err(|e| e.message)?;

                    // U1/T2 (#5): record any tracked file deleted during this AI step ONLY when
                    // Phase 3 did not ignore a late/withdrawn result (and parent folder still exists).
                    if !matches!(
                        finish_outcome,
                        DriverOutcome::ResultIgnoredAfterWithdrawal { .. }
                    ) {
                        for path in &existing_before {
                            let p = Path::new(path);
                            let parent_exists = p
                                .parent()
                                .is_none_or(|dir| dir.as_os_str().is_empty() || dir.is_dir());
                            if !p.exists() && parent_exists {
                                let _ = self.wf.blocks_v1_record_deleted_file(
                                    run_id,
                                    &prepared.canonical_step,
                                    path,
                                );
                            }
                        }
                    }

                    (finish_outcome, finish_card_id)
                }
            }
        };

        match outcome {
            DriverOutcome::Stepped { next_stage_id } => Ok(LoopTickOutcome::Stepped {
                stage_id: next_stage_id,
            }),
            DriverOutcome::StepRetryScheduled { stage_id, .. } => {
                Ok(LoopTickOutcome::Stepped { stage_id })
            }
            DriverOutcome::WaitingForCard { card_id, .. } => Ok(LoopTickOutcome::WaitingForCard {
                card_id: Some(card_id),
            }),
            DriverOutcome::BlockReportReady { result, .. } => {
                Ok(LoopTickOutcome::ReportSaved { result })
            }
            DriverOutcome::NeedsPointsCard { .. }
            | DriverOutcome::NeedsFailedStepCard { .. }
            | DriverOutcome::CircleLimitReached
            | DriverOutcome::BriefTooLong { .. }
            | DriverOutcome::StepNeedsCard { .. }
            | DriverOutcome::PreStartBlocked(_)
            | DriverOutcome::BlockedByGate(RestartDecision::WaitForOldAiCard { .. }) => {
                Ok(LoopTickOutcome::WaitingForCard {
                    card_id: persisted_card_id,
                })
            }
            DriverOutcome::WhereBlockNumberMismatch {
                saved_number,
                server_number,
            } => Ok(LoopTickOutcome::MismatchCard {
                card_id: persisted_card_id.unwrap_or_default(),
                reason: format!(
                    "saved block {saved_number}, server reported block {server_number}"
                ),
            }),
            DriverOutcome::ValidationRejected { message, .. } => Ok(self
                .finish_broken_form(
                    run_id,
                    &persisted_exp.computer,
                    &persisted_exp.flow,
                    &persisted_exp.version,
                    message,
                )
                .await),
            DriverOutcome::UnsupportedStepKind { kind } => {
                let reason = format!("unsupported step kind `{kind}`");
                Ok(self
                    .finish_broken_form(
                        run_id,
                        &persisted_exp.computer,
                        &persisted_exp.flow,
                        &persisted_exp.version,
                        reason,
                    )
                    .await)
            }
            DriverOutcome::WaitingForProvider { reason } => {
                self.set_waiting_reason(run_id, Some(reason.clone()));
                Ok(LoopTickOutcome::RetryLater { reason })
            }
            _ => Ok(LoopTickOutcome::RetryLater {
                reason: "Waiting to continue; will try again automatically.".to_owned(),
            }),
        }
    }

    /// Drives `run_id` through consecutive steps/reports until the run waits for a person card,
    /// ends, hits a mismatch card, or defers.
    pub async fn drive_until_waiting(
        &self,
        run_id: &str,
        port: &mut DaemonDriverPort,
        old_ai_confirmed_gone: bool,
        max_ticks: usize,
    ) -> Result<LoopTickOutcome, String> {
        let mut last = LoopTickOutcome::RetryLater {
            reason: "no ticks executed".to_owned(),
        };
        for _ in 0..max_ticks {
            last = self.tick_run(run_id, port, old_ai_confirmed_gone).await?;
            match &last {
                LoopTickOutcome::RetryLater { reason } => {
                    self.set_waiting_reason(run_id, Some(reason.clone()));
                    return Ok(last);
                }
                LoopTickOutcome::BlockReady { .. }
                | LoopTickOutcome::Stepped { .. }
                | LoopTickOutcome::ReportSaved { .. } => {
                    self.set_waiting_reason(run_id, None);
                    continue;
                }
                _ => {
                    self.set_waiting_reason(run_id, None);
                    return Ok(last);
                }
            }
        }
        Ok(last)
    }

    /// Retries all unresolved sent starts whose HTTP answer was lost using the EXACT SAME saved
    /// `run_id` and request payload (U6).
    pub async fn retry_pending_starts(&self) -> Vec<(String, LoopTickOutcome)> {
        let pending = match self.wf.blocks_v1_list_pending_sent_starts() {
            Ok(p) => p,
            Err(err) => {
                tracing::warn!(error = %err.message, "blocks.v1 pending starts lookup failed");
                return Vec::new();
            }
        };
        let mut results = Vec::new();
        for entry in pending {
            if self.is_owned_by_other_account(&entry.run_id) {
                continue;
            }
            // Z6: never retry a pending start while an unanswered card (e.g. mismatch or
            // broken-form card) is already open for this run.
            if self
                .wf
                .blocks_v1_unanswered_open_card_id(&entry.run_id)
                .ok()
                .flatten()
                .is_some()
            {
                continue;
            }
            if self.is_in_retry_backoff(&entry.run_id) {
                continue;
            }
            let Some(raw) = entry.request_json.as_deref() else {
                continue;
            };
            let Ok(req) = serde_json::from_str::<RunsStartRequest>(raw) else {
                continue;
            };
            match self.start_run(&req, &entry.work_key).await {
                Ok(outcome) => results.push((entry.run_id, outcome)),
                Err(err) => {
                    tracing::warn!(
                        run_id = %entry.run_id,
                        error = %err,
                        "blocks.v1 pending start retry failed"
                    );
                }
            }
        }
        results
    }

    /// Caretaker sweep (U3/U6/X5/X8): retries pending lost starts and drives every eligible open
    /// run in `blocks_v1_run_recovery` CONCURRENTLY (`where` first on a fresh session), respecting
    /// per-run `Retry-After` deadlines and logging errors rather than swallowing them.
    pub async fn drive_open_runs_once<F>(&self, mut make_port: F) -> Vec<(String, LoopTickOutcome)>
    where
        F: FnMut(&str) -> DaemonDriverPort,
    {
        let mut results = self.retry_pending_starts().await;
        let open_ids = match self.wf.blocks_v1_list_open_run_ids() {
            Ok(ids) => ids,
            Err(err) => {
                tracing::warn!(error = %err.message, "blocks.v1 open runs lookup failed");
                return results;
            }
        };
        let mut eligible: Vec<(String, DaemonDriverPort)> = Vec::new();
        for run_id in open_ids {
            if self.is_owned_by_other_account(&run_id) || self.is_in_retry_backoff(&run_id) {
                continue;
            }
            // BB7: runs without a saved block (and not stopped) belong to `retry_pending_starts`
            // so a start mismatch answered with `"Look again"` is retried there instead of
            // failing `tick_run` on missing expectation/block.
            let has_block = self
                .wf
                .blocks_v1_load_expectation(&run_id)
                .ok()
                .flatten()
                .and_then(|e| e.current_block_json)
                .is_some();
            let is_stopped = self
                .wf
                .blocks_v1_load_move_state(&run_id)
                .map(|m| m.stopped_by_person)
                .unwrap_or(false);
            if !has_block && !is_stopped {
                continue;
            }
            let port = make_port(&run_id);
            eligible.push((run_id, port));
        }
        let futures = eligible.into_iter().map(|(run_id, mut port)| async move {
            match self
                .drive_until_waiting(&run_id, &mut port, false, 32)
                .await
            {
                Ok(outcome) => Some((run_id, outcome)),
                Err(err) => {
                    tracing::warn!(
                        run_id = %run_id,
                        error = %err,
                        "blocks.v1 caretaker sweep error"
                    );
                    None
                }
            }
        });
        for item in futures_util::future::join_all(futures)
            .await
            .into_iter()
            .flatten()
        {
            results.push(item);
        }
        results
    }
}
