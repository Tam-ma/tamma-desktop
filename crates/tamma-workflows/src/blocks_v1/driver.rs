//! Full `blocks.v1` piece-1 block driver (`BlockDriver`).
//!
//! Takes a server block `definition`, walks its `inside.stages`, sub-`parts` (`frames`),
//! `routes`, `if` conditions, `loops`/counters/`limit`, `set`, and `reset`, executes every
//! piece-1 step kind (`task`, `check`, `ask`, `look`, `record`, and sub-`part` calls) through
//! [`BlockRunner`]'s single pre-step gate, persists execution state to `blocks_v1_driver_state`
//! after every move so restarts resume cleanly, and prepares the final `RunsReportRequest`
//! payload.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::{Result, WorkflowError};

use super::approvals::{
    AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, OpenPointSnapshot, ShownCard,
};
use super::observer::ObservedEvent;
use super::one_move::global_run_locks;
use super::open_points;
use super::pre_start::{PreStartDecision, PreStartInput, StartCard, StartCardButton};
use super::restart_recovery::{RestartDecision, ServerCapabilitiesState};
#[cfg(any(test, feature = "test-fixtures"))]
use super::runner::RunnerFaults;
use super::runner::{
    AiStepReply, BlockReportMeta, BlockRunner, PreparedAiRunnerStep, RunnerStepOutcome,
};
use super::safety;
use super::step_progress;
use super::validator;
use super::SUPPORTED_BLOCKS_V1_PIECE;

/// Ensures `blocks_v1_driver_state` table exists (migrating older schemas to include
/// `pending_end_result` and `last_chosen_option`).
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_driver_state (
            run_id TEXT PRIMARY KEY,
            block_number INTEGER NOT NULL,
            block_id TEXT NOT NULL,
            frames_json TEXT NOT NULL,
            loops_json TEXT NOT NULL,
            state_json TEXT NOT NULL,
            pending_end_result TEXT,
            last_chosen_option TEXT,
            last_partial_option TEXT,
            last_app_action TEXT,
            known_state_declarations_json TEXT NOT NULL DEFAULT '{}',
            updated_at TEXT NOT NULL
        );",
    )?;
    let mut has_pending_end = false;
    let mut has_last_choice = false;
    let mut has_last_partial = false;
    let mut has_last_app_action = false;
    let mut has_known_state_decls = false;
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_driver_state)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            match col?.as_str() {
                "pending_end_result" => has_pending_end = true,
                "last_chosen_option" => has_last_choice = true,
                "last_partial_option" => has_last_partial = true,
                "last_app_action" => has_last_app_action = true,
                "known_state_declarations_json" => has_known_state_decls = true,
                _ => {}
            }
        }
    }
    if !has_pending_end {
        conn.execute(
            "ALTER TABLE blocks_v1_driver_state ADD COLUMN pending_end_result TEXT",
            [],
        )?;
    }
    if !has_last_choice {
        conn.execute(
            "ALTER TABLE blocks_v1_driver_state ADD COLUMN last_chosen_option TEXT",
            [],
        )?;
    }
    if !has_last_partial {
        conn.execute(
            "ALTER TABLE blocks_v1_driver_state ADD COLUMN last_partial_option TEXT",
            [],
        )?;
    }
    if !has_last_app_action {
        conn.execute(
            "ALTER TABLE blocks_v1_driver_state ADD COLUMN last_app_action TEXT",
            [],
        )?;
    }
    if !has_known_state_decls {
        conn.execute(
            "ALTER TABLE blocks_v1_driver_state ADD COLUMN known_state_declarations_json TEXT NOT NULL DEFAULT '{}'",
            [],
        )?;
    }
    super::service_ipc::ensure_tables(conn)?;
    Ok(())
}

/// One execution frame in a block (`"inside"` or a named entry in `parts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverFrame {
    pub map_name: String,
    pub stage_id: String,
}

/// Durable cursor & state snapshot stored in `blocks_v1_driver_state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedDriverState {
    pub run_id: String,
    pub block_number: u64,
    pub block_id: String,
    pub frames: Vec<DriverFrame>,
    pub loops: HashMap<String, i64>,
    pub state: Map<String, Value>,
    /// Set when the top frame finishes with `result_word` and is waiting on the points card or
    /// final block report so a restart never resets the block back to stage 0.
    #[serde(default)]
    pub pending_end_result: Option<String>,
    /// Chosen flow option saved atomically with the most recent flow-route transition (R10: holds
    /// ONLY flow option words, never app-card action words).
    #[serde(default)]
    pub last_chosen_option: Option<String>,
    /// Real partial-result option word produced by the most recent partial step (S9: `TakePart`
    /// reads this exact recorded option and never guesses from `partly[0]`).
    #[serde(default)]
    pub last_partial_option: Option<String>,
    /// Most recent app-card action applied (`"go_on"`, `"go_on_without_it"`, `"work_on_it_again"`),
    /// kept separate from `last_chosen_option` so flow option names can never collide with app words.
    #[serde(default)]
    pub last_app_action: Option<String>,
    /// Accumulated state field declarations seen across earlier and current blocks of the run so
    /// `reads_state` tasks in later blocks receive the real declaration (Test D).
    #[serde(default)]
    pub known_state_declarations: std::collections::BTreeMap<String, Value>,
}

/// A block handed out by the server (`start`, `report`, or `where`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerBlock {
    pub run_id: String,
    pub computer: String,
    pub flow: String,
    pub version: String,
    pub number: u64,
    pub definition: Value,
    pub parts: Map<String, Value>,
    pub settings: Map<String, Value>,
    pub texts: Map<String, Value>,
    pub ends_as_done: Vec<String>,
    pub inputs: Map<String, Value>,
    pub initial_state: Map<String, Value>,
}

/// Request to present the `"Who may check"` card (or direct person check after `"I check it
/// myself"`) when only the author's model is connected (AA3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhoChecksCardRequest {
    ShowCard {
        reason: String,
        is_check_step: bool,
        project_id: Option<String>,
        subject_version_key: String,
    },
    PersonChecks,
}

/// External IO / UI port implemented by production daemon adapters or deterministic test doubles.
pub trait DriverPort {
    /// Supplies the live pre-start facts (account, verified program, spend/permission state,
    /// project id) before an AI `task` or `check` starts. Returning `None` (unknown) fails closed
    /// and refuses launching the AI.
    fn pre_start_input(&mut self, _run_id: &str, _stage: &Value) -> Option<PreStartInput> {
        None
    }
    /// Variant of [`DriverPort::pre_start_input`] that receives the driver's single shared
    /// resolved list of reviewed prior steps (excluding earlier checks when `reads` is omitted)
    /// so author exclusion at pre-start matches Phase 2 execution.
    fn pre_start_input_with_reads(
        &mut self,
        run_id: &str,
        stage: &Value,
        _resolved_reads: &[String],
    ) -> Option<PreStartInput> {
        self.pre_start_input(run_id, stage)
    }
    /// Optional transient provider waiting reason (e.g. all eligible accounts exhausted or
    /// cooling down) populated by `pre_start_input_with_reads` so the driver waits without
    /// burning a try or showing an untrue card.
    fn provider_waiting_reason(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    /// Optional `"Who may check"` card request populated when only the author's own model is
    /// connected for a check/review step (AA3).
    fn who_checks_card_request(
        &mut self,
        _run_id: &str,
        _stage: &Value,
    ) -> Option<WhoChecksCardRequest> {
        None
    }
    /// Returns `(checker_model, checker_provider, checked_by_kind)` for the AI selected on a
    /// check step so `BlockDriver` records durable check provenance atomically with the result (CC3).
    fn selected_checker_info(
        &mut self,
        _run_id: &str,
        _stage: &Value,
    ) -> Option<(String, String, super::who_checks::CheckedByKind)> {
        None
    }
    /// Optional truthful reason explaining why no AI account can be used for this step (e.g.
    /// no connected accounts, empty role ranking, or all ranked accounts signed out/disabled)
    /// and where to change it (CC13).
    fn no_ai_usable_reason(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    /// Whether at least one OTHER eligible AI exists for this step besides the currently
    /// selected/blocked one (BB13: omit `"Choose another AI"` when nothing else to choose).
    fn has_other_ai_to_choose(&mut self, _run_id: &str, _stage: &Value) -> bool {
        false
    }
    /// Returns `(account_id, model)` of the currently selected/blocked AI for this step so
    /// clicking `"Choose another AI"` names the exact AI left out (BB13).
    fn selected_ai_identity(&mut self, _run_id: &str, _stage: &Value) -> Option<(String, String)> {
        None
    }
    /// Supplies the live work snapshot right after `answer_question` returns (to detect unshown
    /// changes — including files changed from outside — between card display and answer).
    /// Returning `None` (unknown) fails closed and prevents accepting `yes`.
    fn live_work_snapshot(&mut self, _run_id: &str, _stage: &Value) -> Option<LiveWorkSnapshot> {
        None
    }
    /// Whether the work shown on an `ask` card is showable (`false` strips every `yes` option).
    /// Defaults to `false` (fail closed) so unknown never permits `yes`.
    fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
        false
    }
    /// Configured number of retries AFTER the first try (CONTRACT: default `2`, meaning 3 starts
    /// in all before showing the failed-step card).
    fn max_retries_after_first(&self) -> u32 {
        2
    }
    /// Optional git-derived summary of project areas for steps that may read the project.
    /// Returning `None` emits `"The areas can't be listed"` when the step may read the project.
    fn project_areas_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    /// Optional summary of files changed in the run, provided to `check` steps.
    fn changed_files_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        None
    }
    /// Real filesystem paths covered by an `ask` step (S6: shared between Person cards, Level,
    /// and Orchestrator so all three classify buttons and compute digests identically).
    fn tracked_files(&mut self, _run_id: &str, _stage: &Value) -> Vec<String> {
        Vec::new()
    }
    /// Executes an AI `task` or `check` step and returns its reply + chosen option word.
    fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>);
    /// Presents an `ask` card and returns the person's (or level/orchestrator's) answer.
    fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer;
    /// Checks whether a `look` stage is implemented by this port before executing it (W3).
    /// Returns `Err(reason)` when a look is not built yet so the driver refuses plainly instead
    /// of guessing a result.
    fn check_look_supported(&mut self, _stage: &Value) -> std::result::Result<(), String> {
        Ok(())
    }
    /// Runs a deterministic local `look` step and returns one of `stage["options"]`.
    fn run_look(&mut self, stage: &Value) -> String;
    /// Runs a deterministic local `look` step and returns `(optional_result_text, chosen_option)`.
    /// The result text (or `chosen_option` when `None`) is saved in `blocks_v1_texts` under the
    /// canonical `box/step` name so downstream steps can read it.
    fn run_look_with_text(&mut self, stage: &Value) -> (Option<String>, String) {
        (None, self.run_look(stage))
    }
    /// Runs a deterministic local `record` step and returns `(note_text, chosen_option)`.
    fn run_record(&mut self, stage: &Value) -> (String, String);
}

/// Outcome of driving one step or a whole block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverOutcome {
    /// Advanced one step and persisted the new frame cursor.
    Stepped { next_stage_id: String },
    /// Stopped at a flow question after saving the authoritative open card in
    /// `blocks_v1_open_cards`; waiting for `blocks_v1.answer`.
    WaitingForCard {
        card_id: String,
        question_id: String,
    },
    /// A `task` failed or lacked a required document, but retry budget remains -> stay on
    /// `stage_id` and retry.
    StepRetryScheduled { stage_id: String, try_count: u32 },
    /// Transient provider/network/quota/sign-out condition: wait without burning a failed try (W11).
    WaitingForProvider { reason: String },
    /// Non-transient provider condition that will not end by itself (e.g. `context_too_small`,
    /// `disk_full`, empty `waiting_on`): open a card without burning a try (BB2).
    StepNeedsCard {
        reason: String,
        has_other_ai: bool,
        account_id: Option<String>,
        model: Option<String>,
    },
    /// A `task` exhausted its retry cap -> show the app's own failed-step card with the last
    /// cleaned failure reason.
    NeedsFailedStepCard {
        stage_id: String,
        try_count: u32,
        last_reason: Option<String>,
    },
    /// Assembled step brief exceeded the AI context window without silent truncation.
    BriefTooLong {
        total_bytes: usize,
        max_bytes: usize,
        has_other_ai: bool,
        account_id: Option<String>,
        model: Option<String>,
    },
    /// AI returned after a withdrawal was saved -> result ignored, saved work kept.
    ResultIgnoredAfterWithdrawal {
        saved_artifacts_summary: Option<String>,
    },
    /// Reached a block exit and saved the durable block report.
    BlockReportReady {
        result: String,
        report_json: String,
        partial_steps: Vec<String>,
        missing_steps: Vec<String>,
    },
    /// Block tried to finish as done while open points remain -> points card needed.
    NeedsPointsCard {
        open_point_ids: Vec<String>,
        partial_steps: Vec<String>,
    },
    /// Stopped by the single pre-step gate (stop, late-no, pending report, `where`, old AI, or
    /// server rollback).
    BlockedByGate(RestartDecision),
    /// Pre-start check refused launching the AI and produced a start card (e.g. unreadable list of
    /// noes -> "Try again" / "End the run", CONTRACT line 130) or Orchestrator handover.
    PreStartBlocked(PreStartDecision),
    /// An `ask` answer was not accepted (e.g. stale version, missing tick, or refused) and the
    /// card must be re-shown instead of silently routing to another option.
    AskNotAccepted(AnswerOutcome),
    /// A step kind not supported in piece 1 was encountered -> refused plainly.
    UnsupportedStepKind { kind: String },
    /// Exceeded maximum step transitions in one block visit (safety circle cap).
    CircleLimitReached,
    /// Flow/block rejected by validator.
    ValidationRejected { code: &'static str, message: String },
    /// After a restart with no report waiting, `where` named a different block number than the
    /// one saved locally: do not auto-end, keep local work, and show the mismatch card
    /// ("Look again" / "End the run").
    WhereBlockNumberMismatch {
        saved_number: u64,
        server_number: u64,
    },
}

/// Loads persisted driver state for `run_id`, if any.
pub fn load_driver_state(conn: &Connection, run_id: &str) -> Result<Option<PersistedDriverState>> {
    type DriverStateRow = (
        i64,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    );
    let row: Option<DriverStateRow> = conn
        .query_row(
            "SELECT block_number, block_id, frames_json, loops_json, state_json,
                    pending_end_result, last_chosen_option, last_partial_option, last_app_action,
                    known_state_declarations_json
             FROM blocks_v1_driver_state
             WHERE run_id = ?1",
            params![run_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            },
        )
        .optional()?;
    let Some((
        num,
        block_id,
        frames_raw,
        loops_raw,
        state_raw,
        pending_end_result,
        last_chosen_option,
        last_partial_option,
        last_app_action,
        known_state_decls_raw,
    )) = row
    else {
        return Ok(None);
    };
    let frames: Vec<DriverFrame> = serde_json::from_str(&frames_raw)
        .map_err(|e| WorkflowError::invalid(format!("corrupt driver frames: {e}")))?;
    let loops: HashMap<String, i64> = serde_json::from_str(&loops_raw)
        .map_err(|e| WorkflowError::invalid(format!("corrupt driver loops: {e}")))?;
    let state: Map<String, Value> = serde_json::from_str(&state_raw)
        .map_err(|e| WorkflowError::invalid(format!("corrupt driver state: {e}")))?;
    let known_state_declarations: std::collections::BTreeMap<String, Value> =
        serde_json::from_str(&known_state_decls_raw).unwrap_or_default();
    Ok(Some(PersistedDriverState {
        run_id: run_id.to_owned(),
        block_number: u64::try_from(num).unwrap_or(0),
        block_id,
        frames,
        loops,
        state,
        pending_end_result,
        last_chosen_option,
        last_partial_option,
        last_app_action,
        known_state_declarations,
    }))
}

/// Persists `st` inside an existing transaction so step results, answers, and record notes commit
/// atomically in ONE write together with the next step cursor, chosen option, counters, and state.
pub fn save_driver_state_in_tx(
    tx: &Connection,
    st: &PersistedDriverState,
    now: &str,
) -> Result<()> {
    let frames_json = serde_json::to_string(&st.frames)
        .map_err(|e| WorkflowError::invalid(format!("serialize frames: {e}")))?;
    let loops_json = serde_json::to_string(&st.loops)
        .map_err(|e| WorkflowError::invalid(format!("serialize loops: {e}")))?;
    let state_json = serde_json::to_string(&st.state)
        .map_err(|e| WorkflowError::invalid(format!("serialize state: {e}")))?;
    let known_state_declarations_json = serde_json::to_string(&st.known_state_declarations)
        .map_err(|e| WorkflowError::invalid(format!("serialize known_state_declarations: {e}")))?;
    tx.execute(
        "INSERT OR REPLACE INTO blocks_v1_driver_state (
            run_id, block_number, block_id, frames_json, loops_json, state_json,
            pending_end_result, last_chosen_option, last_partial_option, last_app_action,
            known_state_declarations_json, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            st.run_id,
            i64::try_from(st.block_number).unwrap_or(i64::MAX),
            st.block_id,
            frames_json,
            loops_json,
            state_json,
            st.pending_end_result,
            st.last_chosen_option,
            st.last_partial_option,
            st.last_app_action,
            known_state_declarations_json,
            now,
        ],
    )?;
    Ok(())
}

pub fn save_driver_state(
    conn: &mut Connection,
    st: &PersistedDriverState,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(&st.run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        save_driver_state_in_tx(&tx, st, now)?;
        tx.commit()?;
        Ok(())
    })
}

/// Prepared AI `task`/`check` step returned by [`BlockDriver::prepare_step_interactive`]
/// AFTER Phase 1 durably persisted `blocks_v1_ai_starts` + `BegunState::AiStartWritten` and
/// scrubbed the outbound brief. The caller releases the SQLite lock, executes the AI on its own
/// thread, and then commits the reply via [`BlockDriver::finish_ai_step_interactive`] (U2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedAiStep {
    pub run_id: String,
    pub block_number: u64,
    pub map_name: String,
    pub stage_id: String,
    pub stage_idx: usize,
    pub canonical_step: String,
    pub start_id: String,
    pub cleaned_stage: Value,
    pub scrubbed_brief: String,
    pub valid_options: Vec<String>,
    pub reads_owned: Vec<String>,
    pub review_reads: Vec<String>,
    pub done_when_doc: bool,
    pub total_starts: u32,
    pub pending_word_ids: Vec<String>,
    pub open_wish_count_at_start: usize,
    pub checker_info: Option<(String, String, super::who_checks::CheckedByKind)>,
    pub check_started_subjects: Vec<(String, u32, String)>,
    #[serde(default)]
    pub has_other_ai: bool,
    #[serde(default)]
    pub selected_ai: Option<(String, String)>,
}

/// Outcome of [`BlockDriver::prepare_step_interactive`] (U2).
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum PreparedStepOutcome {
    /// Non-AI step (or early gate/card stop) completed immediately under the short lock.
    Completed(DriverOutcome),
    /// AI step is prepared and durably marked begun; release SQLite lock and run the AI now.
    RunAi(PreparedAiStep),
}

#[cfg(any(test, feature = "test-fixtures"))]
macro_rules! make_runner {
    ($this:expr) => {
        BlockRunner::with_piece_and_faults($this.conn, $this.supported_piece, $this.faults)
    };
}

#[cfg(not(any(test, feature = "test-fixtures")))]
macro_rules! make_runner {
    ($this:expr) => {
        BlockRunner::with_piece($this.conn, $this.supported_piece)
    };
}

/// Full piece-1 block driver walking a [`ServerBlock`] through [`BlockRunner`].
#[derive(Debug)]
pub struct BlockDriver<'a> {
    conn: &'a mut Connection,
    supported_piece: u32,
    #[cfg(any(test, feature = "test-fixtures"))]
    faults: RunnerFaults,
    observed: Vec<ObservedEvent>,
    start_seq: u64,
}

impl<'a> BlockDriver<'a> {
    /// Creates a production driver using `SUPPORTED_BLOCKS_V1_PIECE` and no injected faults.
    pub fn new(conn: &'a mut Connection) -> Self {
        Self::with_piece(conn, SUPPORTED_BLOCKS_V1_PIECE)
    }

    /// Creates a production driver with explicit `supported_piece` and no fault switches (V7).
    pub fn with_piece(conn: &'a mut Connection, supported_piece: u32) -> Self {
        Self {
            conn,
            supported_piece,
            #[cfg(any(test, feature = "test-fixtures"))]
            faults: RunnerFaults::none(),
            observed: Vec::new(),
            start_seq: 0,
        }
    }

    /// Creates a driver with explicit `supported_piece` and optional faults (test-only, V7).
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_piece_and_faults(
        conn: &'a mut Connection,
        supported_piece: u32,
        faults: RunnerFaults,
    ) -> Self {
        Self {
            conn,
            supported_piece,
            faults,
            observed: Vec::new(),
            start_seq: 0,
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
    fn fault_split_driver_state_write(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.split_driver_state_write
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_skip_unshowable_yes_strip(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_unshowable_yes_strip
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_send_report_before_persisting_in_flight(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.send_report_before_persisting_in_flight
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    pub fn observed_events(&self) -> &[ObservedEvent] {
        &self.observed
    }

    pub(crate) fn conn_mut(&mut self) -> &mut Connection {
        self.conn
    }

    pub(crate) fn into_conn(self) -> &'a mut Connection {
        self.conn
    }

    /// Initializes durable driver state for `block` (or resumes an existing persisted state for
    /// the same `(run_id, block_number)` after a restart) inside an existing `IMMEDIATE`
    /// transaction. When `clear_accepted_report` is true, clears the accepted report in the SAME
    /// transaction right after validating the block-number transition, and if `late_no_stop_pressed`
    /// was set during that in-flight report, immediately persists the `stopped` report (`state: {}`)
    /// for `block`.
    pub fn init_or_resume_block_in_tx(
        tx: &Connection,
        supported_piece: u32,
        block: &ServerBlock,
        clear_accepted_report: bool,
        now: &str,
    ) -> Result<std::result::Result<PersistedDriverState, DriverOutcome>> {
        // Validate the block definition directly against `supported_piece` before starting.
        if !block.parts.is_empty() && supported_piece < 3 {
            return Ok(Err(DriverOutcome::ValidationRejected {
                code: "not_built_yet",
                message: super::UNSUPPORTED_MESSAGE.to_owned(),
            }));
        }
        if supported_piece < 2 {
            for sdef in block.settings.values() {
                if let Some(dm) = sdef.as_object() {
                    if dm.get("type").and_then(Value::as_str) == Some("word")
                        || dm.contains_key("values")
                        || dm.contains_key("from_project")
                    {
                        return Ok(Err(DriverOutcome::ValidationRejected {
                            code: "not_built_yet",
                            message: super::UNSUPPORTED_MESSAGE.to_owned(),
                        }));
                    }
                }
            }
        }
        if let Err(err) =
            validator::validate_block_for_piece(&block.definition, "block", supported_piece)
        {
            return Ok(Err(DriverOutcome::ValidationRejected {
                code: err.code,
                message: err.message,
            }));
        }

        if let Some(existing) = load_driver_state(tx, &block.run_id)? {
            let has_unfinished_local_block =
                !existing.frames.is_empty() || existing.pending_end_result.is_some();
            if existing.block_number == block.number && has_unfinished_local_block {
                if clear_accepted_report {
                    super::one_move::clear_accepted_report_in_tx(tx, &block.run_id, now)?;
                }
                return Ok(Ok(existing));
            }
            if existing.block_number != block.number {
                let move_state = super::one_move::load_state(tx, &block.run_id)?;
                if has_unfinished_local_block || move_state.pending_report.is_some() {
                    let is_expected_next_for_waiting_report = move_state.pending_report.is_some()
                        && block.number == existing.block_number.saturating_add(1);
                    if !is_expected_next_for_waiting_report {
                        return Ok(Err(DriverOutcome::WhereBlockNumberMismatch {
                            saved_number: existing.block_number,
                            server_number: block.number,
                        }));
                    }
                }
            }
        }

        if clear_accepted_report {
            super::one_move::clear_accepted_report_in_tx(tx, &block.run_id, now)?;
        }

        let block_id = block
            .definition
            .get("stage_id")
            .and_then(Value::as_str)
            .ok_or_else(|| WorkflowError::invalid("block definition missing stage_id"))?
            .to_owned();

        // Item 5 (CONTRACT line 98): if "Stop it" was pressed while an earlier report was in
        // flight and that report was accepted, build and persist the `stopped` report (`state: {}`)
        // for the block that is open now so `SendStoppedReport` always has a valid payload.
        let move_state_after_check = super::one_move::load_state(tx, &block.run_id)?;
        if move_state_after_check.late_no_stop_pressed
            && move_state_after_check.pending_report.is_none()
            && !move_state_after_check.stopped_by_person
        {
            let _ = super::one_move::ensure_stopped_report_for_open_block_in_tx(
                tx,
                &block.run_id,
                &block.computer,
                &block.flow,
                &block.version,
                &block_id,
                block.number,
                now,
            )?;
        }

        let first_stage = block
            .definition
            .pointer("/inside/stages/0/stage_id")
            .and_then(Value::as_str)
            .ok_or_else(|| WorkflowError::invalid("block definition missing inside.stages[0]"))?
            .to_owned();

        let mut known_state_declarations = std::collections::BTreeMap::new();
        if let Some(prev) = load_driver_state(tx, &block.run_id)? {
            known_state_declarations.extend(prev.known_state_declarations);
        }
        if let Some(decls) = block.definition.get("state").and_then(Value::as_object) {
            for (k, v) in decls {
                known_state_declarations.insert(k.clone(), v.clone());
            }
        }
        let st = PersistedDriverState {
            run_id: block.run_id.clone(),
            block_number: block.number,
            block_id,
            frames: vec![DriverFrame {
                map_name: "inside".to_owned(),
                stage_id: first_stage,
            }],
            loops: HashMap::new(),
            state: block.initial_state.clone(),
            pending_end_result: None,
            last_chosen_option: None,
            last_partial_option: None,
            last_app_action: None,
            known_state_declarations,
        };
        save_driver_state_in_tx(tx, &st, now)?;
        Ok(Ok(st))
    }

    /// Initializes durable driver state for `block` (or resumes an existing persisted state for
    /// the same `(run_id, block_number)` after a restart).
    pub fn init_or_resume_block(
        &mut self,
        block: &ServerBlock,
        now: &str,
    ) -> Result<std::result::Result<PersistedDriverState, DriverOutcome>> {
        global_run_locks().with_lock(&block.run_id, || {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let res =
                Self::init_or_resume_block_in_tx(&tx, self.supported_piece, block, false, now)?;
            if res.is_ok() {
                tx.commit()?;
            }
            Ok(res)
        })
    }

    /// Returns the canonical step name (`box/step`, or `box/part/step` inside a sub-part) used
    /// consistently across results, tries, notes, open points, and AI starts so two blocks with a
    /// step of the same bare name never overwrite each other.
    pub fn canonical_step_name(st: &PersistedDriverState, frame: &DriverFrame) -> String {
        if frame.map_name == "inside" {
            format!("{}/{}", st.block_id, frame.stage_id)
        } else {
            format!("{}/{}/{}", st.block_id, frame.map_name, frame.stage_id)
        }
    }

    /// Resolves `stage["reads"]` into canonical step names (CONTRACT line 337):
    /// - Explicit `box/step` (or `box/part/step`) entries are kept as-is.
    /// - Bare `step` entries resolve in priority order:
    ///   1. Same sub-part (`{block_id}/{map_name}/{step}`) when inside a sub-part.
    ///   2. Same block (`{block_id}/{step}`).
    ///   3. Unique step with matching trailing `/{step}` in an earlier block of this run.
    ///   4. Legacy bare `step` row if present.
    ///   5. Default canonical name in the current map so `[read ...] ... has no result yet` names
    ///      the step canonically.
    /// - When `reads` is absent (not present on `stage`), returns the newest saved version of
    ///   every task and look that ran before this step across all blocks, oldest first (excluding
    ///   `current_canonical_step`, which is provided separately as own last result).
    fn resolve_read_step_names(
        conn: &Connection,
        run_id: &str,
        block_id: &str,
        map_name: &str,
        stage: &Value,
        current_canonical_step: &str,
    ) -> Result<Vec<String>> {
        let all_prior = super::safety::list_all_latest_versions_oldest_first(conn, run_id)?;
        if let Some(arr) = stage.get("reads").and_then(Value::as_array) {
            let mut out = Vec::with_capacity(arr.len());
            for raw in arr.iter().filter_map(Value::as_str) {
                if raw.contains('/') {
                    out.push(raw.to_owned());
                    continue;
                }
                let suffix = format!("/{raw}");
                let matches: Vec<&str> = all_prior
                    .iter()
                    .map(|v| v.step_id.as_str())
                    .filter(|id| *id == raw || id.ends_with(&suffix))
                    .collect();
                if !matches.is_empty() {
                    for m in matches {
                        out.push(m.to_owned());
                    }
                    continue;
                }
                let fallback = if map_name != "inside" {
                    format!("{block_id}/{map_name}/{raw}")
                } else {
                    format!("{block_id}/{raw}")
                };
                out.push(fallback);
            }
            return Ok(out);
        }
        Ok(all_prior
            .into_iter()
            .map(|v| v.step_id)
            .filter(|id| id != current_canonical_step)
            .collect())
    }

    /// Resolves the canonical step names whose authors must be excluded for a review/check step
    /// from ONE shared rule used by both pre-start and execution:
    /// - When `stage["reads"]` is explicitly declared, returns `reads_owned` as resolved.
    /// - When `stage["reads"]` is omitted, returns all prior task steps from `reads_owned`,
    ///   excluding earlier checks (stages marked `kind == "check"`, `check`, or `work == "review"`,
    ///   or recorded in `blocks_v1_ai_starts` with `work_kind` in `("check", "review")`).
    fn resolve_review_subject_step_names(
        conn: &Connection,
        block: &ServerBlock,
        block_id: &str,
        stage: &Value,
        reads_owned: &[String],
    ) -> Vec<String> {
        if stage.get("reads").and_then(Value::as_array).is_some() {
            return reads_owned.to_vec();
        }
        let mut check_canonicals: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let collect_checks =
            |map: &Value, prefix: &str, out: &mut std::collections::HashSet<String>| {
                if let Some(stages) = map.get("stages").and_then(Value::as_array) {
                    for s in stages {
                        let kind = s.get("kind").and_then(Value::as_str).unwrap_or("");
                        let work = s.get("work").and_then(Value::as_str).unwrap_or("");
                        let is_chk =
                            kind == "check" || s.get("check").is_some() || work == "review";
                        if is_chk {
                            if let Some(sid) = s.get("stage_id").and_then(Value::as_str) {
                                out.insert(format!("{prefix}/{sid}"));
                            }
                        }
                    }
                }
            };
        if let Some(inside) = block.definition.get("inside") {
            collect_checks(inside, block_id, &mut check_canonicals);
        }
        for (pname, pmap) in &block.parts {
            collect_checks(pmap, &format!("{block_id}/{pname}"), &mut check_canonicals);
        }

        let mut out = Vec::with_capacity(reads_owned.len());
        for step_id in reads_owned {
            if check_canonicals.contains(step_id) {
                continue;
            }
            let recorded_as_check: bool = conn
                .query_row(
                    "SELECT work_kind FROM blocks_v1_ai_starts
                     WHERE run_id = ?1 AND step_id = ?2
                     ORDER BY rowid DESC LIMIT 1",
                    params![&block.run_id, step_id],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .is_some_and(|wk| matches!(wk.as_str(), "check" | "review"));
            if recorded_as_check {
                continue;
            }
            out.push(step_id.clone());
        }
        out
    }

    /// Normalizes an AI step reply against the stage's declared options and routes:
    /// - Rejects AI-emitted `not_allowed` as unusable.
    /// - Converts `failed` (when not routed), `cannot` (when not routed), and `blocked` (when not
    ///   routed) into `AiStepReply::Failed` so their explanation is preserved and counted as a try
    ///   instead of rolling back with a missing-route error.
    fn normalize_ai_step_reply(
        stage: &Value,
        valid_options: &[String],
        reply: AiStepReply,
        chosen_opt: Option<String>,
    ) -> (AiStepReply, Option<String>) {
        let has_route = |key: &str| -> bool {
            stage
                .get("routes")
                .and_then(Value::as_object)
                .is_some_and(|r| r.contains_key(key))
        };
        if chosen_opt.as_deref() == Some("not_allowed") {
            let maybe_text = match reply {
                AiStepReply::Done { text, .. }
                | AiStepReply::OnlyAPart { text }
                | AiStepReply::Blocked { explanation: text } => Some(text),
                AiStepReply::Failed { maybe_text } | AiStepReply::Unusable { maybe_text, .. } => {
                    maybe_text
                }
                AiStepReply::Waiting { reason } | AiStepReply::NeedsCard { reason } => Some(reason),
            };
            return (
                AiStepReply::Unusable {
                    maybe_text,
                    reason: "AI may not return reserved option `not_allowed`".to_owned(),
                },
                None,
            );
        }
        match reply {
            AiStepReply::Done { text, has_document } => match chosen_opt {
                None => (
                    AiStepReply::Unusable {
                        maybe_text: Some(text),
                        reason: "AI reply did not include an option word".to_owned(),
                    },
                    None,
                ),
                Some(ref w) if w == "failed" && !has_route("failed") => (
                    AiStepReply::Failed {
                        maybe_text: Some(text),
                    },
                    None,
                ),
                Some(ref w) if w == "cannot" && !has_route("cannot") => (
                    AiStepReply::Failed {
                        maybe_text: Some(text),
                    },
                    None,
                ),
                Some(ref w) if w == "blocked" => {
                    if has_route("blocked") {
                        (AiStepReply::Blocked { explanation: text }, Some(w.clone()))
                    } else {
                        (
                            AiStepReply::Failed {
                                maybe_text: Some(text),
                            },
                            None,
                        )
                    }
                }
                Some(ref w)
                    if !valid_options.is_empty() && !valid_options.iter().any(|v| v == w) =>
                {
                    (
                        AiStepReply::Unusable {
                            maybe_text: Some(text),
                            reason: format!("AI reply used unknown option word `{w}`"),
                        },
                        None,
                    )
                }
                Some(w) => (AiStepReply::Done { text, has_document }, Some(w)),
            },
            AiStepReply::OnlyAPart { text } => match chosen_opt {
                None => (
                    AiStepReply::Unusable {
                        maybe_text: Some(text),
                        reason: "AI reply did not include an option word".to_owned(),
                    },
                    None,
                ),
                Some(ref w)
                    if !valid_options.is_empty() && !valid_options.iter().any(|v| v == w) =>
                {
                    (
                        AiStepReply::Unusable {
                            maybe_text: Some(text),
                            reason: format!("AI reply used unknown option word `{w}`"),
                        },
                        None,
                    )
                }
                Some(w) => (AiStepReply::OnlyAPart { text }, Some(w)),
            },
            AiStepReply::Blocked { explanation } => {
                if has_route("blocked") {
                    (
                        AiStepReply::Blocked { explanation },
                        Some("blocked".to_owned()),
                    )
                } else {
                    (
                        AiStepReply::Failed {
                            maybe_text: Some(explanation),
                        },
                        None,
                    )
                }
            }
            other => (other, chosen_opt),
        }
    }

    fn current_map<'b>(block: &'b ServerBlock, map_name: &str) -> Result<&'b Value> {
        if map_name == "inside" {
            block
                .definition
                .get("inside")
                .ok_or_else(|| WorkflowError::invalid("block missing inside map"))
        } else {
            block
                .parts
                .get(map_name)
                .ok_or_else(|| WorkflowError::invalid(format!("unknown part `{map_name}`")))
        }
    }

    fn find_stage<'b>(map: &'b Value, stage_id: &str) -> Result<(usize, &'b Value)> {
        let stages = map
            .get("stages")
            .and_then(Value::as_array)
            .ok_or_else(|| WorkflowError::invalid("map missing stages array"))?;
        stages
            .iter()
            .enumerate()
            .find(|(_, s)| s.get("stage_id").and_then(Value::as_str) == Some(stage_id))
            .ok_or_else(|| WorkflowError::invalid(format!("stage `{stage_id}` not found")))
    }

    fn eval_condition(cond: &Value, block: &ServerBlock, state: &Map<String, Value>) -> bool {
        if let Some(setting_name) = cond.get("setting").and_then(Value::as_str) {
            let def = block
                .settings
                .get(setting_name)
                .and_then(|s| s.get("default"));
            return def == cond.get("is");
        }
        if let Some(field) = cond.get("field").and_then(Value::as_str) {
            let val = state.get(field).or_else(|| block.inputs.get(field));
            if let Some(expected) = cond.get("is") {
                return val == Some(expected);
            }
            if let Some(at_least) = cond.get("at_least").and_then(Value::as_i64) {
                return val.and_then(Value::as_i64).is_some_and(|n| n >= at_least);
            }
        }
        false
    }

    fn loop_limit(map: &Value, block: &ServerBlock, loop_name: &str) -> (i64, Option<String>) {
        let Some(cfg) = map.get("loops").and_then(|l| l.get(loop_name)) else {
            return (1, None);
        };
        let max_val = cfg.get("max");
        let top = if let Some(n) = max_val.and_then(Value::as_i64) {
            n
        } else if let Some(setting_name) = max_val
            .and_then(|m| m.get("setting"))
            .and_then(Value::as_str)
        {
            block
                .settings
                .get(setting_name)
                .and_then(|s| s.get("default"))
                .and_then(Value::as_i64)
                .unwrap_or(1)
        } else {
            1
        };
        let state_field = cfg.get("state").and_then(Value::as_str).map(str::to_owned);
        (top, state_field)
    }

    /// Resolves a route object/string, updating `st.loops` and `st.state` for `loop`/`reset`/`set`,
    /// and returns either `NextStage(stage_id)` or `EndFrame(result_word)`.
    fn resolve_route(
        route: &Value,
        map: &Value,
        map_name: &str,
        stage_idx: usize,
        block: &ServerBlock,
        st: &mut PersistedDriverState,
    ) -> Result<RouteTarget> {
        let mut cur = route;
        for _ in 0..32 {
            if cur.as_str() == Some("next") {
                let stages = map
                    .get("stages")
                    .and_then(Value::as_array)
                    .ok_or_else(|| WorkflowError::invalid("map missing stages"))?;
                let next_st = stages
                    .get(stage_idx + 1)
                    .and_then(|s| s.get("stage_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| WorkflowError::invalid("route `next` past last stage"))?;
                return Ok(RouteTarget::Goto(next_st.to_owned()));
            }
            let Some(obj) = cur.as_object() else {
                return Err(WorkflowError::invalid("invalid route value"));
            };
            if let Some(cond) = obj.get("if") {
                let branch = if Self::eval_condition(cond, block, &st.state) {
                    obj.get("then")
                } else {
                    obj.get("else")
                };
                cur = branch.ok_or_else(|| WorkflowError::invalid("if route missing branch"))?;
                continue;
            }
            if let Some(loop_name) = obj.get("loop").and_then(Value::as_str) {
                let key = format!("{map_name}.{loop_name}");
                let (top, state_field) = Self::loop_limit(map, block, loop_name);
                let current_count = if let Some(ref field) = state_field {
                    st.state.get(field).and_then(Value::as_i64).unwrap_or(0)
                } else {
                    *st.loops.get(&key).unwrap_or(&0)
                };
                if current_count >= top {
                    cur = obj
                        .get("else")
                        .ok_or_else(|| WorkflowError::invalid("loop route missing else"))?;
                    continue;
                }
                if let Some(field) = state_field {
                    st.state
                        .insert(field, Value::Number((current_count + 1).into()));
                } else {
                    st.loops.insert(key, current_count + 1);
                }
            }
            if let Some(resets) = obj.get("reset").and_then(Value::as_array) {
                for r in resets.iter().filter_map(Value::as_str) {
                    let (_, state_field) = Self::loop_limit(map, block, r);
                    if let Some(field) = state_field {
                        st.state.insert(field, Value::Number(0.into()));
                    } else {
                        st.loops.insert(format!("{map_name}.{r}"), 0);
                    }
                }
            }
            if let Some(sets) = obj.get("set").and_then(Value::as_object) {
                for (k, v) in sets {
                    st.state.insert(k.clone(), v.clone());
                }
            }
            if let Some(end_word) = obj.get("end").and_then(Value::as_str) {
                return Ok(RouteTarget::EndFrame(end_word.to_owned()));
            }
            if let Some(goto_id) = obj.get("goto").and_then(Value::as_str) {
                return Ok(RouteTarget::Goto(goto_id.to_owned()));
            }
            return Err(WorkflowError::invalid("route has neither goto nor end"));
        }
        Err(WorkflowError::invalid("route evaluation exceeded depth"))
    }

    /// Pure route transition from `(block, st, chosen_option)` using the active top frame.
    /// Shared by both `BlockDriver` and `service_ipc::blocks_v1_answer` so person, level, and
    /// Orchestrator answers all advance counters, resets, limits, state fields, and block endings
    /// identically.
    pub fn compute_transition_for_state(
        block: &ServerBlock,
        st: &PersistedDriverState,
        chosen_option: &str,
    ) -> Result<(PersistedDriverState, String, TransitionTarget)> {
        let top_frame = st
            .frames
            .last()
            .ok_or_else(|| WorkflowError::invalid("driver state has no active frame"))?;
        let map = Self::current_map(block, &top_frame.map_name)?;
        let (stage_idx, stage) = Self::find_stage(map, &top_frame.stage_id)?;
        Self::compute_transition(
            block,
            st,
            map,
            &top_frame.map_name,
            stage_idx,
            stage,
            chosen_option,
        )
    }

    /// Pure route transition for an explicit app-card route JSON value (e.g. a stage's
    /// `without_it` route) from the active top frame. Records `app_action` in `last_app_action`
    /// without touching `last_chosen_option` (R10).
    pub fn compute_transition_for_app_route(
        block: &ServerBlock,
        st: &PersistedDriverState,
        route_val: &Value,
        app_action: &str,
    ) -> Result<(PersistedDriverState, String, TransitionTarget)> {
        let top_frame = st
            .frames
            .last()
            .ok_or_else(|| WorkflowError::invalid("driver state has no active frame"))?;
        let map = Self::current_map(block, &top_frame.map_name)?;
        let (stage_idx, _stage) = Self::find_stage(map, &top_frame.stage_id)?;
        let (mut next_st, label, target) = Self::compute_transition_with_route(
            block,
            st,
            map,
            &top_frame.map_name,
            stage_idx,
            route_val,
            None,
        )?;
        next_st.last_app_action = Some(app_action.to_owned());
        Ok((next_st, label, target))
    }

    /// Pure route transition for an explicit route JSON value from the active top frame.
    pub fn compute_transition_for_route(
        block: &ServerBlock,
        st: &PersistedDriverState,
        route_val: &Value,
        chosen_option: &str,
    ) -> Result<(PersistedDriverState, String, TransitionTarget)> {
        let top_frame = st
            .frames
            .last()
            .ok_or_else(|| WorkflowError::invalid("driver state has no active frame"))?;
        let map = Self::current_map(block, &top_frame.map_name)?;
        let (stage_idx, _stage) = Self::find_stage(map, &top_frame.stage_id)?;
        Self::compute_transition_with_route(
            block,
            st,
            map,
            &top_frame.map_name,
            stage_idx,
            route_val,
            Some(chosen_option),
        )
    }

    /// Returns `true` iff `block` allows `"Give a direction"` / `"Work on it again"` (CONTRACT
    /// lines 62 & 182: only in a block with at most one non-`"stopped"` result and no state
    /// fields, otherwise the server could observe what the person's words changed).
    pub fn block_allows_give_direction(block: &ServerBlock) -> bool {
        let non_stopped_results = block
            .definition
            .get("routes")
            .and_then(Value::as_object)
            .map(|r| r.keys().filter(|k| k.as_str() != "stopped").count())
            .unwrap_or(0);
        let has_state_fields = !block.initial_state.is_empty()
            || block
                .definition
                .get("state")
                .and_then(Value::as_object)
                .is_some_and(|s| !s.is_empty());
        non_stopped_results == 1 && !has_state_fields
    }

    /// Walks reachable non-failure paths from `route` in `map` as they stand right now (using
    /// `st.loops` / `st.state` without mutating `st`) to classify an `ask` option per CONTRACT
    /// lines 163–169.
    #[allow(clippy::too_many_arguments)]
    fn analyze_ask_option_route(
        route: &Value,
        map: &Value,
        map_name: &str,
        ask_stage_idx: usize,
        ask_stage_id: &str,
        block: &ServerBlock,
        st: &PersistedDriverState,
        reads_owned: &[String],
        tracked_files: &[String],
    ) -> RouteAnalysis {
        let mut analysis = RouteAnalysis::default();
        let stages = match map.get("stages").and_then(Value::as_array) {
            Some(s) => s,
            None => {
                analysis.unknown = true;
                return analysis;
            }
        };
        let mut sim_st = st.clone();
        let first_target =
            match Self::resolve_route(route, map, map_name, ask_stage_idx, block, &mut sim_st) {
                Ok(t) => t,
                Err(_) => {
                    analysis.unknown = true;
                    return analysis;
                }
            };
        let read_canonical: std::collections::HashSet<&str> =
            reads_owned.iter().map(String::as_str).collect();
        let canonical_for = |stage_id: &str| -> String {
            if map_name == "inside" {
                format!("{}/{stage_id}", st.block_id)
            } else {
                format!("{}/{map_name}/{stage_id}", st.block_id)
            }
        };
        let work_includes_files = !tracked_files.is_empty()
            || reads_owned.iter().any(|r| {
                stages.iter().any(|s| {
                    let sid = s.get("stage_id").and_then(Value::as_str).unwrap_or("");
                    canonical_for(sid) == *r && Self::stage_may_change_files(s)
                })
            });

        let mut stack: Vec<(RouteTarget, PersistedDriverState)> = vec![(first_target, sim_st)];
        let mut visited_stages: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut steps = 0usize;

        while let Some((target, cur_st)) = stack.pop() {
            steps += 1;
            if steps > 128 {
                analysis.unknown = true;
                break;
            }
            match target {
                RouteTarget::EndFrame(end_word) => {
                    if end_word == "stopped" {
                        analysis.reaches_stopped_end = true;
                    } else {
                        analysis.reaches_non_stopped_end = true;
                    }
                }
                RouteTarget::Goto(next_id) => {
                    if next_id == ask_stage_id {
                        analysis.hits_later_ask_same_work = true;
                        analysis.leads_back_to_self = true;
                        continue;
                    }
                    if !visited_stages.insert(next_id.clone()) {
                        continue;
                    }
                    let Ok((sidx, stage)) = Self::find_stage(map, &next_id) else {
                        analysis.unknown = true;
                        continue;
                    };
                    let kind = stage.get("kind").and_then(Value::as_str).unwrap_or("");
                    let next_canon = canonical_for(&next_id);
                    match kind {
                        "task" => {
                            let is_check = stage.get("check").is_some()
                                || stage.get("work").and_then(Value::as_str) == Some("review");
                            if !is_check {
                                let reworks_read = if read_canonical.is_empty() {
                                    // Without explicit `reads`, any prior task in this map is part
                                    // of the work shown on this question.
                                    sidx < ask_stage_idx
                                } else {
                                    // M2: compare whole canonical names, never bare suffixes.
                                    read_canonical.contains(next_canon.as_str())
                                };
                                if reworks_read
                                    || (work_includes_files && Self::stage_may_change_files(stage))
                                {
                                    analysis.reworks_same_work = true;
                                } else {
                                    analysis.goes_on_to_other_work = true;
                                }
                            } else {
                                analysis.goes_on_to_other_work = true;
                            }
                        }
                        "ask" => {
                            let other_reads = stage.get("reads").and_then(Value::as_array);
                            let overlaps = match other_reads {
                                None => true, // CONTRACT line 168: later ask without `reads` always counts.
                                Some(arr) => arr.iter().filter_map(Value::as_str).any(|r| {
                                    if read_canonical.is_empty() {
                                        return true;
                                    }
                                    if r.contains('/') {
                                        read_canonical.contains(r)
                                    } else {
                                        let rc = canonical_for(r);
                                        read_canonical.contains(rc.as_str())
                                    }
                                }),
                            };
                            if overlaps {
                                analysis.hits_later_ask_same_work = true;
                            } else {
                                analysis.goes_on_to_other_work = true;
                            }
                        }
                        // S7: ONLY known harmless kinds (`look`, `record`) pass through; any other
                        // kind (unknown / future step kind / part) marks `unknown = true` so the
                        // option is never classified as `is_yes`.
                        "look" | "record" => {}
                        _ => {
                            analysis.unknown = true;
                            continue;
                        }
                    }
                    // Follow non-failure outgoing routes (`routes` keys except `"failed"`).
                    if let Some(routes_obj) = stage.get("routes").and_then(Value::as_object) {
                        for (opt_key, rval) in routes_obj {
                            if opt_key == "failed" {
                                continue;
                            }
                            let mut branch_st = cur_st.clone();
                            match Self::resolve_route(
                                rval,
                                map,
                                map_name,
                                sidx,
                                block,
                                &mut branch_st,
                            ) {
                                Ok(nt) => stack.push((nt, branch_st)),
                                Err(_) => {
                                    // S7: unresolvable route fails closed (`unknown = true`).
                                    analysis.unknown = true;
                                }
                            }
                        }
                    } else {
                        analysis.unknown = true;
                    }
                }
            }
        }
        analysis
    }

    /// Single canonical tool table for whether a tool may change files (M1).
    /// Only known read-only tools return `false`; `"edit"`, `"write"`, `"test_run"`,
    /// `"edit_files"`, `"run"`, `"run_commands"`, `"git"`, AND any unknown tool return `true`.
    pub fn tool_may_change_files(tool: &str) -> bool {
        !matches!(
            tool,
            "read" | "read_files" | "search" | "grep" | "glob" | "list"
        )
    }

    fn stage_may_change_files(stage: &Value) -> bool {
        if stage.get("work").and_then(Value::as_str) == Some("change_files") {
            return true;
        }
        stage
            .get("allowed_tools")
            .or_else(|| stage.get("tools"))
            .and_then(Value::as_array)
            .is_some_and(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .any(Self::tool_may_change_files)
            })
    }

    /// Single canonical button classifier (CONTRACT lines 163–171) used by cards, levels, and the
    /// Orchestrator. Derives `is_yes`, `app_word`, and cleaned display `label` strictly from the
    /// route graph — NEVER by guessing from button names.
    ///
    /// When `work_showable == false` (CONTRACT line 171), filters to ONLY `no`, `"Work on it
    /// again"`, and `"End the run"`.
    #[allow(clippy::too_many_arguments)]
    pub fn classify_ask_buttons(
        block: &ServerBlock,
        st: &PersistedDriverState,
        map: &Value,
        map_name: &str,
        stage_idx: usize,
        stage: &Value,
        text_entry: Option<&Value>,
        work_showable: bool,
        reads_owned: &[String],
        tracked_files: &[String],
        private_values: &[String],
    ) -> Result<Vec<super::service_ipc::SavedCardButton>> {
        let no_opt = stage.get("no").and_then(Value::as_str);
        let yes_opt = stage.get("yes").and_then(Value::as_str);
        let handover_opt = stage.get("handover").and_then(Value::as_str);
        let takes_words_map = stage.get("takes_words").and_then(Value::as_object);
        let text_words_map = text_entry
            .and_then(|t| t.get("takes_words"))
            .and_then(Value::as_object);
        let flow_option_labels = text_entry
            .and_then(|t| t.get("options"))
            .and_then(Value::as_object);
        let routes = stage.get("routes").and_then(Value::as_object);
        let ask_stage_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let options: Vec<String> = stage
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_else(|| {
                routes
                    .map(|r| r.keys().cloned().collect())
                    .unwrap_or_default()
            });
        let non_no_count = options
            .iter()
            .filter(|id| no_opt != Some(id.as_str()) && handover_opt != Some(id.as_str()))
            .count();

        let mut out = Vec::with_capacity(options.len());
        for id in options {
            let is_no = no_opt == Some(id.as_str());
            let is_handover = handover_opt == Some(id.as_str());
            let takes_words = takes_words_map
                .and_then(|m| m.get(&id))
                .or_else(|| text_words_map.and_then(|m| m.get(&id)))
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_owned();
            let route_val = routes.and_then(|r| r.get(&id));
            let analysis = match route_val {
                Some(rv) => Self::analyze_ask_option_route(
                    rv,
                    map,
                    map_name,
                    stage_idx,
                    ask_stage_id,
                    block,
                    st,
                    reads_owned,
                    tracked_files,
                ),
                None => RouteAnalysis {
                    unknown: true,
                    ..RouteAnalysis::default()
                },
            };

            let is_yes = !is_no
                && !is_handover
                && takes_words == "none"
                && !analysis.unknown
                && !analysis.reworks_same_work
                && !analysis.hits_later_ask_same_work
                && (analysis.reaches_non_stopped_end
                    || (analysis.goes_on_to_other_work
                        && (non_no_count == 1 || yes_opt == Some(id.as_str()))));

            let app_word = if is_yes {
                "Yes"
            } else if is_no {
                if analysis.reaches_stopped_end
                    && !analysis.reaches_non_stopped_end
                    && !analysis.reworks_same_work
                {
                    "No, end the run"
                } else if analysis.reworks_same_work || analysis.leads_back_to_self {
                    "No, work on it again"
                } else {
                    "No"
                }
            } else if analysis.reaches_stopped_end
                && !analysis.reaches_non_stopped_end
                && !analysis.reworks_same_work
            {
                "End the run"
            } else if analysis.reworks_same_work
                || (analysis.leads_back_to_self && !analysis.reaches_non_stopped_end)
            {
                "Work on it again"
            } else {
                "Goes on"
            };

            let raw_flow_label = flow_option_labels
                .and_then(|m| m.get(&id))
                .and_then(Value::as_str);
            let cleaned_flow_label = match raw_flow_label {
                Some(raw) if !raw.trim().is_empty() => Some(
                    super::safety::scan_and_clean(raw.trim(), private_values)
                        .map_err(|e| WorkflowError::invalid(e.reason))?
                        .text,
                ),
                _ => None,
            };
            let label = match cleaned_flow_label {
                Some(fl)
                    if !fl.eq_ignore_ascii_case(app_word)
                        && !app_word
                            .to_ascii_lowercase()
                            .ends_with(&fl.to_ascii_lowercase()) =>
                {
                    format!("{app_word}: {fl}")
                }
                _ => app_word.to_owned(),
            };

            let next_step = route_val
                .and_then(|rv| {
                    rv.as_str()
                        .or_else(|| rv.get("goto").and_then(Value::as_str))
                        .or_else(|| rv.get("end").and_then(Value::as_str))
                })
                .unwrap_or("next")
                .to_owned();

            out.push(super::service_ipc::SavedCardButton {
                id,
                is_yes,
                is_no,
                is_handover,
                takes_words,
                next_step,
                app_word: app_word.to_owned(),
                label,
            });
        }

        // CONTRACT line 171: when work cannot be shown, ONLY the `no`, "Work on it again", and
        // "End the run" buttons remain on the card.
        if !work_showable {
            out.retain(|b| {
                b.is_no || b.app_word == "Work on it again" || b.app_word == "End the run"
            });
        }
        Ok(out)
    }

    /// Consumes ONLY queued app-card directives that `BlockDriver` actually executes here.
    /// Host-level directives (`look_again`, `choose_another_ai`, `wait`, `who_checks` choices,
    /// non-failed-step `try_again`) stay unconsumed (`consumed = 0`) until the host loop executes
    /// them and calls `blocks_v1_consume_card_action`.
    pub fn apply_pending_card_actions(&mut self, run_id: &str, now: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT action_id, card_kind, action FROM blocks_v1_card_actions
             WHERE run_id = ?1 AND consumed = 0
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows: Vec<(String, String, String)> = stmt
            .query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut applied = Vec::new();
        global_run_locks().with_lock(run_id, || -> Result<()> {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (action_id, card_kind, action) in &rows {
                let handled = match (card_kind.as_str(), action.as_str()) {
                    ("circle_limit", "go_on") => {
                        if let Some(mut st) = load_driver_state(&tx, run_id)? {
                            // CONTRACT line 194 & R10: settles only this standstill; never wipes
                            // flow counters and never writes app words into `last_chosen_option`.
                            st.last_app_action = Some("go_on".to_owned());
                            save_driver_state_in_tx(&tx, &st, now)?;
                        }
                        true
                    }
                    _ => false,
                };
                if handled {
                    tx.execute(
                        "UPDATE blocks_v1_card_actions SET consumed = 1 WHERE action_id = ?1",
                        params![action_id],
                    )?;
                    applied.push(action.clone());
                }
            }
            tx.commit()?;
            Ok(())
        })?;
        Ok(applied)
    }

    /// Interactive step helper: runs `task`, `look`, `record`, and `part` calls normally, but when
    /// it reaches an `ask` step it persists the authoritative open card (including `block_json`,
    /// `previous_driver_state_json`, `card_display_json`, and real `tracked_files`) in
    /// `blocks_v1_open_cards` and returns [`DriverOutcome::WaitingForCard`] so the real window or
    /// caller answers exclusively through `blocks_v1.answer`.
    /// Phase 1 of an interactive step (U2):
    /// - For non-AI steps (`ask`, `look`, `record`, `set`, `part`, or block end), executes the step
    ///   immediately under the short lock and returns [`PreparedStepOutcome::Completed`].
    /// - For AI `task` / `check` steps, runs the pre-step gate, assembles & scrubs the brief, and
    ///   durably writes `blocks_v1_ai_starts` + `BegunState::AiStartWritten`, then returns
    ///   [`PreparedStepOutcome::RunAi`] so the caller can release the SQLite lock while the AI
    ///   executes on its own thread.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_step_interactive<P: DriverPort>(
        &mut self,
        block: &ServerBlock,
        st: &mut PersistedDriverState,
        port: &mut P,
        tracked_files: &[String],
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<PreparedStepOutcome> {
        let applied_actions = self.apply_pending_card_actions(&block.run_id, now)?;
        if !applied_actions.is_empty() {
            if let Some(fresh_st) = load_driver_state(self.conn, &block.run_id)? {
                *st = fresh_st;
            }
        }
        if st.pending_end_result.is_some() {
            return Ok(PreparedStepOutcome::Completed(self.step_once_interactive(
                block,
                st,
                port,
                tracked_files,
                private_values,
                server_caps,
                where_checked_this_session,
                old_ai_confirmed_gone,
                now,
            )?));
        }
        let Some(top_frame) = st.frames.last().cloned() else {
            return Err(WorkflowError::invalid(
                "driver state has no active frame and no pending end result",
            ));
        };
        let map = Self::current_map(block, &top_frame.map_name)?;
        let (stage_idx, stage) = Self::find_stage(map, &top_frame.stage_id)?;
        let kind = stage
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if stage.get("part").is_some() || !matches!(kind, "task" | "check") {
            return Ok(PreparedStepOutcome::Completed(self.step_once_interactive(
                block,
                st,
                port,
                tracked_files,
                private_values,
                server_caps,
                where_checked_this_session,
                old_ai_confirmed_gone,
                now,
            )?));
        }

        let canonical_step = Self::canonical_step_name(st, &top_frame);
        // Check restart / unfinished-AI / stop / late-no / pending-report gates BEFORE probing
        // ProviderHub (`pre_start_input_with_reads`) so an open earlier AI start never even
        // probes provider binaries before returning `WaitForOldAiCard` (CC6).
        let gate_dec = super::restart_recovery::decide_after_restart(
            self.conn,
            &block.run_id,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
        )?;
        let skip_gate_for_fault = self.fault_skip_late_no_hold()
            && matches!(gate_dec, RestartDecision::WaitForLateNoCard);
        if gate_dec != RestartDecision::ContinueRun && !skip_gate_for_fault {
            return Ok(PreparedStepOutcome::Completed(
                DriverOutcome::BlockedByGate(gate_dec),
            ));
        }
        let is_check = kind == "check"
            || stage.get("check").is_some()
            || stage.get("work").and_then(Value::as_str) == Some("review");
        self.start_seq += 1;
        let start_id = format!(
            "{}:b{}:s{}:{}",
            block.run_id,
            block.number,
            self.start_seq,
            uuid::Uuid::new_v4()
        );
        let reads_owned = Self::resolve_read_step_names(
            self.conn,
            &block.run_id,
            &st.block_id,
            &top_frame.map_name,
            stage,
            &canonical_step,
        )?;
        let review_reads = Self::resolve_review_subject_step_names(
            self.conn,
            block,
            &st.block_id,
            stage,
            &reads_owned,
        );
        let reads_refs: Vec<&str> = reads_owned.iter().map(String::as_str).collect();
        let done_when_str = stage.get("done_when").and_then(Value::as_str);
        let done_when_doc = done_when_str == Some("document");
        let total_starts = port.max_retries_after_first().saturating_add(1).max(1);
        let stage_brief = stage.get("brief").and_then(Value::as_str);
        let role = stage.get("role").and_then(Value::as_str);
        let uses_skills: Vec<String> = stage
            .get("uses")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let acceptance_checks: Vec<String> = stage
            .get("acceptance_checks")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let request_text = block
            .inputs
            .get("request")
            .and_then(Value::as_str)
            .or_else(|| block.inputs.get("prompt").and_then(Value::as_str));
        let own_last_result = if is_check {
            None
        } else {
            super::safety::latest_version(self.conn, &block.run_id, &canonical_step)?
                .map(|v| v.text)
        };
        let may_read_project = stage
            .get("allowed_tools")
            .or_else(|| stage.get("tools"))
            .and_then(Value::as_array)
            .is_some_and(|a| {
                a.iter().filter_map(Value::as_str).any(|t| {
                    matches!(
                        t,
                        "read"
                            | "edit"
                            | "run"
                            | "read_files"
                            | "edit_files"
                            | "run_commands"
                            | "git"
                    )
                })
            });
        let valid_options: Vec<String> = stage
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut cleaned_stage = super::safety::clean_json_value_everywhere(stage, private_values)?;
        if let Some(obj) = cleaned_stage.as_object_mut() {
            obj.insert("__canonical_step".into(), json!(canonical_step));
        }
        let Some(mut pre) =
            port.pre_start_input_with_reads(&block.run_id, &cleaned_stage, &review_reads)
        else {
            if let Some(reason) = port.provider_waiting_reason(&block.run_id, &cleaned_stage) {
                return Ok(PreparedStepOutcome::Completed(
                    DriverOutcome::WaitingForProvider { reason },
                ));
            }
            return Ok(PreparedStepOutcome::Completed(
                DriverOutcome::PreStartBlocked(PreStartDecision::ShowStartCard(StartCard::simple(
                    "pre-start facts are unavailable for this AI step".to_owned(),
                    vec![StartCardButton::ChooseAnotherAi, StartCardButton::EndTheRun],
                    true,
                ))),
            ));
        };
        if pre.account_id.is_none() {
            if let Some(req) = port.who_checks_card_request(&block.run_id, &cleaned_stage) {
                let dec = match req {
                    WhoChecksCardRequest::ShowCard {
                        reason,
                        is_check_step,
                        project_id,
                        subject_version_key,
                    } => PreStartDecision::ShowWhoChecksCard {
                        reason,
                        is_check_step,
                        project_id,
                        subject_version_key,
                    },
                    WhoChecksCardRequest::PersonChecks => PreStartDecision::PersonChecks {
                        stage_id: canonical_step.clone(),
                    },
                };
                return Ok(PreparedStepOutcome::Completed(
                    DriverOutcome::PreStartBlocked(dec),
                ));
            }
            if let Some(reason) = port.provider_waiting_reason(&block.run_id, &cleaned_stage) {
                return Ok(PreparedStepOutcome::Completed(
                    DriverOutcome::WaitingForProvider { reason },
                ));
            }
            if let Some(reason) = port.no_ai_usable_reason(&block.run_id, &cleaned_stage) {
                return Ok(PreparedStepOutcome::Completed(
                    DriverOutcome::PreStartBlocked(PreStartDecision::ShowStartCard(
                        StartCard::simple(reason, vec![StartCardButton::EndTheRun], true),
                    )),
                ));
            }
        }
        pre.step_id = canonical_step.clone();

        let all_words =
            super::choice_with_words::list_all_person_words_newest_first(self.conn, &block.run_id)?;
        let person_words_newest_first: Vec<String> = all_words
            .into_iter()
            .map(|(qid, choice, w)| format!("[question {qid}, choice {choice}] {w}"))
            .collect();
        let pending_word_ids: Vec<String> =
            super::choice_with_words::undelivered_words(self.conn, &block.run_id)?
                .into_iter()
                .map(|(id, _)| id)
                .collect();
        let project_areas = port.project_areas_summary(&block.run_id, &cleaned_stage);
        let changed_files = if is_check {
            port.changed_files_summary(&block.run_id, &cleaned_stage)
        } else {
            None
        };
        let stage_options: Vec<String> = stage
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let partly_options: Vec<String> = stage
            .get("partly")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let state_entries: Vec<(String, Value, Value)> = stage
            .get("reads_state")
            .and_then(Value::as_array)
            .map(|arr| {
                let decls = block.definition.get("state").and_then(Value::as_object);
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|field| {
                        let decl = decls
                            .and_then(|d| d.get(field))
                            .or_else(|| st.known_state_declarations.get(field))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let val = st.state.get(field).cloned().unwrap_or(Value::Null);
                        (field.to_owned(), decl, val)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let extra_brief = step_progress::ExtraBriefInputs {
            stage_brief,
            role,
            uses_skills: &uses_skills,
            done_when: done_when_str,
            acceptance_checks: &acceptance_checks,
            request_text,
            own_last_result: own_last_result.as_deref(),
            is_check,
            changed_files_summary: changed_files.as_deref(),
            may_read_project,
            stage_options: &stage_options,
            partly_options: &partly_options,
            state_entries: &state_entries,
        };

        let prep = {
            let mut runner = make_runner!(self);
            let out = runner.prepare_ai_task_step(
                &block.run_id,
                &start_id,
                &pre,
                &extra_brief,
                &reads_refs,
                &person_words_newest_first,
                project_areas.as_deref(),
                private_values,
                server_caps,
                where_checked_this_session,
                old_ai_confirmed_gone,
                now,
            )?;
            self.observed
                .extend(runner.observed_events().iter().cloned());
            out
        };

        match prep {
            PreparedAiRunnerStep::Early(RunnerStepOutcome::BlockedByGate(dec)) => Ok(
                PreparedStepOutcome::Completed(DriverOutcome::BlockedByGate(dec)),
            ),
            PreparedAiRunnerStep::Early(RunnerStepOutcome::PreStartBlocked(mut dec)) => {
                // BB13: attach selected AI identity and omit `"Choose another AI"` when there is
                // no other eligible AI to choose for this step.
                if let PreStartDecision::ShowStartCard(ref mut card) = dec {
                    if let Some((aid, mdl)) =
                        port.selected_ai_identity(&block.run_id, &cleaned_stage)
                    {
                        if card.account_id.is_none() {
                            card.account_id = Some(aid);
                        }
                        if card.model.is_none() {
                            card.model = Some(mdl);
                        }
                    }
                    if !port.has_other_ai_to_choose(&block.run_id, &cleaned_stage) {
                        card.buttons
                            .retain(|b| !matches!(b, StartCardButton::ChooseAnotherAi));
                    }
                }
                Ok(PreparedStepOutcome::Completed(
                    DriverOutcome::PreStartBlocked(dec),
                ))
            }
            PreparedAiRunnerStep::Early(RunnerStepOutcome::BriefTooLong {
                total_bytes,
                max_bytes,
            }) => {
                let has_other_ai = port.has_other_ai_to_choose(&block.run_id, &cleaned_stage);
                let selected_ai = port.selected_ai_identity(&block.run_id, &cleaned_stage);
                Ok(PreparedStepOutcome::Completed(
                    DriverOutcome::BriefTooLong {
                        total_bytes,
                        max_bytes,
                        has_other_ai,
                        account_id: selected_ai.as_ref().map(|(a, _)| a.clone()),
                        model: selected_ai.as_ref().map(|(_, m)| m.clone()),
                    },
                ))
            }
            PreparedAiRunnerStep::Early(other) => Err(WorkflowError::invalid(format!(
                "unexpected early prepare outcome: {other:?}"
            ))),
            PreparedAiRunnerStep::Ready { scrubbed_brief } => {
                let open_wish_count_at_start: usize = self
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM blocks_v1_wishes
                         WHERE run_id = ?1 AND task_settled = 0",
                        params![&block.run_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap_or(0)
                    .max(0) as usize;
                let is_check_stage = stage.get("check").is_some()
                    || stage.get("work").and_then(Value::as_str) == Some("review");
                let checker_info = if is_check_stage {
                    port.selected_checker_info(&block.run_id, &cleaned_stage)
                } else {
                    None
                };
                let mut check_started_subjects: Vec<(String, u32, String)> = Vec::new();
                if is_check_stage {
                    if review_reads.is_empty() {
                        if let Ok(all) =
                            safety::list_all_latest_versions_oldest_first(self.conn, &block.run_id)
                        {
                            for saved in all {
                                check_started_subjects.push((
                                    saved.step_id,
                                    saved.version,
                                    saved.sha256,
                                ));
                            }
                        }
                    } else {
                        for step in &review_reads {
                            let bare = step.rsplit('/').next().unwrap_or(step.as_str());
                            let found = safety::latest_version(self.conn, &block.run_id, step)
                                .ok()
                                .flatten()
                                .or_else(|| {
                                    safety::latest_version(self.conn, &block.run_id, bare)
                                        .ok()
                                        .flatten()
                                });
                            if let Some(saved) = found {
                                check_started_subjects.push((
                                    saved.step_id,
                                    saved.version,
                                    saved.sha256,
                                ));
                            }
                        }
                    }
                }
                let has_other_ai = port.has_other_ai_to_choose(&block.run_id, &cleaned_stage);
                let selected_ai = port.selected_ai_identity(&block.run_id, &cleaned_stage);
                Ok(PreparedStepOutcome::RunAi(PreparedAiStep {
                    run_id: block.run_id.clone(),
                    block_number: block.number,
                    map_name: top_frame.map_name,
                    stage_id: top_frame.stage_id,
                    stage_idx,
                    canonical_step,
                    start_id,
                    cleaned_stage,
                    scrubbed_brief,
                    valid_options,
                    reads_owned,
                    review_reads,
                    done_when_doc,
                    total_starts,
                    pending_word_ids,
                    open_wish_count_at_start,
                    checker_info,
                    check_started_subjects,
                    has_other_ai,
                    selected_ai,
                }))
            }
        }
    }

    /// Records AI check provenance and verdict inside the active commit transaction (CC3),
    /// failing closed (rolling back the transition) if the check was voided or refused.
    #[allow(clippy::too_many_arguments)]
    fn record_ai_check_outcome_in_tx(
        tx: &Connection,
        run_id: &str,
        canonical_step: &str,
        start_id: &str,
        stage: &Value,
        checker_info: Option<&(String, String, super::who_checks::CheckedByKind)>,
        check_started_subjects: &[(String, u32, String)],
        verdict: &str,
        now: &str,
    ) -> Result<()> {
        let Some(check_obj) = stage.get("check") else {
            return Ok(());
        };
        let good_word = check_obj
            .get("good")
            .and_then(Value::as_str)
            .unwrap_or("ok");
        let (model, provider, checked_by_kind) = checker_info.cloned().unwrap_or_else(|| {
            (
                "unknown".to_owned(),
                "unknown".to_owned(),
                super::who_checks::CheckedByKind::NotCheckedBySecondAi,
            )
        });
        let policy = match checked_by_kind {
            super::who_checks::CheckedByKind::AnotherModel => {
                super::who_checks::WhoMayCheck::OtherModel
            }
            super::who_checks::CheckedByKind::SameModelFreshStart
            | super::who_checks::CheckedByKind::NotCheckedBySecondAi => {
                super::who_checks::WhoMayCheck::AnyFreshStart
            }
        };
        let checker = super::who_checks::CheckerIdentity {
            conversation_id: format!("check:{run_id}:{start_id}"),
            model,
            provider,
            is_fresh_start: true,
        };
        let check_outcome = |outcome: super::who_checks::CheckOutcome| -> Result<()> {
            match outcome {
                super::who_checks::CheckOutcome::RecordedPassed
                | super::who_checks::CheckOutcome::RecordedNotGood
                | super::who_checks::CheckOutcome::RecordedLeftOutOrNotAllowed => Ok(()),
                super::who_checks::CheckOutcome::VoidedContentChanged => Err(
                    WorkflowError::invalid("check result voided because checked content changed"),
                ),
                super::who_checks::CheckOutcome::VoidedMissingEvidence => Err(
                    WorkflowError::invalid("check result voided because evidence was missing"),
                ),
                super::who_checks::CheckOutcome::RefusedIneligibleChecker { reason } => {
                    Err(WorkflowError::invalid(format!(
                        "check result refused for ineligible checker: {reason}"
                    )))
                }
            }
        };
        if check_started_subjects.is_empty() {
            let out = super::who_checks::record_check_result_in_tx(
                tx,
                run_id,
                canonical_step,
                canonical_step,
                policy,
                Some(&checker),
                checked_by_kind,
                true,
                1,
                "no-prior-text",
                1,
                "no-prior-text",
                verdict,
                good_word,
                now,
            )?;
            check_outcome(out)?;
        } else {
            for (item_key, started_ver, started_digest) in check_started_subjects {
                let live = safety::latest_version(tx, run_id, item_key)?;
                let (live_ver, live_digest) = live
                    .map(|s| (s.version, s.sha256))
                    .unwrap_or((*started_ver, started_digest.clone()));
                let out = super::who_checks::record_check_result_in_tx(
                    tx,
                    run_id,
                    item_key,
                    canonical_step,
                    policy,
                    Some(&checker),
                    checked_by_kind,
                    true,
                    *started_ver,
                    started_digest,
                    live_ver,
                    &live_digest,
                    verdict,
                    good_word,
                    now,
                )?;
                check_outcome(out)?;
            }
        }
        Ok(())
    }

    /// Phase 3 of an AI step (U2): re-verifies that the run was not stopped, held by late-no,
    /// given a waiting message, or moved to another block/stage while the AI ran, and then
    /// atomically commits the AI reply + driver transition in ONE `IMMEDIATE` transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_ai_step_interactive(
        &mut self,
        block: &ServerBlock,
        prepared: &PreparedAiStep,
        reply: AiStepReply,
        chosen_opt: Option<String>,
        author_record: Option<&super::who_checks::AuthorRecord>,
        private_values: &[String],
        now: &str,
    ) -> Result<DriverOutcome> {
        // W6: only Stop, active late-no hold, or an already-finished run discards a late AI
        // result. A person message arriving during an AI step is an open wish and NEVER throws
        // finished work away.
        let move_st = super::one_move::load_state(self.conn, &prepared.run_id)?;
        if move_st.stopped_by_person
            || move_st.late_no_hold
            || matches!(
                move_st.begun,
                super::one_move::BegunState::RunAlreadyFinished
            )
        {
            let _ = super::pre_start::mark_ai_start_finished(self.conn, &prepared.start_id, now);
            return Ok(DriverOutcome::ResultIgnoredAfterWithdrawal {
                saved_artifacts_summary: Some(
                    "run was stopped or held by late-no while the AI was running".to_owned(),
                ),
            });
        }
        let Some(mut st) = load_driver_state(self.conn, &prepared.run_id)? else {
            let _ = super::pre_start::mark_ai_start_finished(self.conn, &prepared.start_id, now);
            return Ok(DriverOutcome::ResultIgnoredAfterWithdrawal {
                saved_artifacts_summary: Some("driver state no longer present".to_owned()),
            });
        };
        let same_spot = st.block_number == prepared.block_number
            && st.frames.last().is_some_and(|f| {
                f.map_name == prepared.map_name && f.stage_id == prepared.stage_id
            });
        if !same_spot {
            let _ = super::pre_start::mark_ai_start_finished(self.conn, &prepared.start_id, now);
            return Ok(DriverOutcome::ResultIgnoredAfterWithdrawal {
                saved_artifacts_summary: Some(
                    "run moved to another block or step while AI was running".to_owned(),
                ),
            });
        }

        let map = Self::current_map(block, &prepared.map_name)?;
        let (stage_idx, stage) = Self::find_stage(map, &prepared.stage_id)?;
        let (normalized_reply, chosen_override) =
            Self::normalize_ai_step_reply(stage, &prepared.valid_options, reply, chosen_opt);

        let reads_refs: Vec<&str> = prepared.reads_owned.iter().map(String::as_str).collect();
        let split_fault = self.fault_split_driver_state_write();
        let mut committed_transition: Option<(PersistedDriverState, TransitionTarget)> = None;
        let mut partial_st_saved: Option<PersistedDriverState> = None;

        let step_out = {
            let mut runner = make_runner!(self);
            let out = runner.commit_ai_task_reply(
                &prepared.run_id,
                &prepared.start_id,
                &prepared.canonical_step,
                &reads_refs,
                prepared.done_when_doc,
                prepared.total_starts,
                private_values,
                now,
                normalized_reply,
                |tx, default_route_key| {
                    let opt = if matches!(default_route_key, "done" | "a_part") {
                        chosen_override.as_deref().unwrap_or(default_route_key)
                    } else {
                        default_route_key
                    };
                    if default_route_key == "a_part" {
                        if let Some(author) = author_record {
                            let saved_ver = super::safety::latest_version(
                                tx,
                                &prepared.run_id,
                                &prepared.canonical_step,
                            )?
                            .map(|v| v.version)
                            .unwrap_or(1);
                            super::who_checks::record_work_author_in_tx(
                                tx,
                                &prepared.run_id,
                                &prepared.canonical_step,
                                saved_ver,
                                author,
                                now,
                            )?;
                        }
                        let mut stayed_st = st.clone();
                        stayed_st.last_partial_option =
                            Some(format!("{}::{opt}", prepared.canonical_step));
                        if !split_fault {
                            save_driver_state_in_tx(tx, &stayed_st, now)?;
                        }
                        partial_st_saved = Some(stayed_st);
                        return Ok(());
                    }
                    if default_route_key == "done" {
                        if let Some(author) = author_record {
                            let saved_ver = super::safety::latest_version(
                                tx,
                                &prepared.run_id,
                                &prepared.canonical_step,
                            )?
                            .map(|v| v.version)
                            .unwrap_or(1);
                            super::who_checks::record_work_author_in_tx(
                                tx,
                                &prepared.run_id,
                                &prepared.canonical_step,
                                saved_ver,
                                author,
                                now,
                            )?;
                        }
                    }
                    let (mut next_st, _label, target) = Self::compute_transition(
                        block,
                        &st,
                        map,
                        &prepared.map_name,
                        stage_idx,
                        stage,
                        opt,
                    )?;
                    // CC3: record check provenance and result atomically inside the same
                    // transaction as the AI step result and driver state transition, failing
                    // closed if the check was voided or refused.
                    Self::record_ai_check_outcome_in_tx(
                        tx,
                        &prepared.run_id,
                        &prepared.canonical_step,
                        &prepared.start_id,
                        stage,
                        prepared.checker_info.as_ref(),
                        &prepared.check_started_subjects,
                        opt,
                        now,
                    )?;
                    next_st.last_partial_option = None;
                    if !split_fault {
                        save_driver_state_in_tx(tx, &next_st, now)?;
                    }
                    committed_transition = Some((next_st, target));
                    Ok(())
                },
            )?;
            self.observed
                .extend(runner.observed_events().iter().cloned());
            out
        };

        if !prepared.pending_word_ids.is_empty()
            && matches!(
                step_out,
                RunnerStepOutcome::StepSaved { .. }
                    | RunnerStepOutcome::StepPartialRetryOrCard { .. }
                    | RunnerStepOutcome::StepBlocked { .. }
                    | RunnerStepOutcome::StepRetryOrFailedCard { .. }
            )
        {
            let _ = super::choice_with_words::mark_words_delivered_to_ai(
                self.conn,
                &prepared.run_id,
                &prepared.pending_word_ids,
            );
        }

        match step_out {
            RunnerStepOutcome::BlockedByGate(dec) => Ok(DriverOutcome::BlockedByGate(dec)),
            RunnerStepOutcome::PreStartBlocked(dec) => Ok(DriverOutcome::PreStartBlocked(dec)),
            RunnerStepOutcome::BriefTooLong {
                total_bytes,
                max_bytes,
            } => Ok(DriverOutcome::BriefTooLong {
                total_bytes,
                max_bytes,
                has_other_ai: prepared.has_other_ai,
                account_id: prepared.selected_ai.as_ref().map(|(a, _)| a.clone()),
                model: prepared.selected_ai.as_ref().map(|(_, m)| m.clone()),
            }),
            RunnerStepOutcome::ResultIgnoredAfterWithdrawal {
                saved_artifacts_summary,
            } => Ok(DriverOutcome::ResultIgnoredAfterWithdrawal {
                saved_artifacts_summary,
            }),
            RunnerStepOutcome::StepPartialRetryOrCard {
                try_count,
                cap_reached,
                ..
            } => {
                if split_fault {
                    return Err(WorkflowError::invalid(
                        "simulated crash between partial result write and driver state write",
                    ));
                }
                if let Some(stayed) = partial_st_saved {
                    st = stayed;
                }
                let _ = st;
                if cap_reached {
                    Ok(DriverOutcome::NeedsFailedStepCard {
                        stage_id: prepared.canonical_step.clone(),
                        try_count,
                        last_reason: Some("step made only a part".to_owned()),
                    })
                } else {
                    Ok(DriverOutcome::StepRetryScheduled {
                        stage_id: prepared.canonical_step.clone(),
                        try_count,
                    })
                }
            }
            RunnerStepOutcome::WaitingForProvider { reason } => {
                Ok(DriverOutcome::WaitingForProvider { reason })
            }
            RunnerStepOutcome::StepNeedsCard { reason } => Ok(DriverOutcome::StepNeedsCard {
                reason,
                has_other_ai: prepared.has_other_ai,
                account_id: prepared.selected_ai.as_ref().map(|(a, _)| a.clone()),
                model: prepared.selected_ai.as_ref().map(|(_, m)| m.clone()),
            }),
            RunnerStepOutcome::StepRetryOrFailedCard {
                try_count,
                cap_reached,
            } => {
                if cap_reached {
                    let last_reason = step_progress::get_step_try_state(
                        self.conn,
                        &prepared.run_id,
                        &prepared.canonical_step,
                    )?
                    .last_failed_reason;
                    Ok(DriverOutcome::NeedsFailedStepCard {
                        stage_id: prepared.canonical_step.clone(),
                        try_count,
                        last_reason,
                    })
                } else {
                    Ok(DriverOutcome::StepRetryScheduled {
                        stage_id: prepared.canonical_step.clone(),
                        try_count,
                    })
                }
            }
            RunnerStepOutcome::StepSaved { .. } | RunnerStepOutcome::StepBlocked { .. } => {
                if split_fault {
                    return Err(WorkflowError::invalid(
                        "simulated crash between task result write and driver state write",
                    ));
                }
                let (next_st, target) = committed_transition
                    .ok_or_else(|| WorkflowError::invalid("missing committed task transition"))?;
                st = next_st;
                match target {
                    TransitionTarget::NextStage(next_id) => Ok(DriverOutcome::Stepped {
                        next_stage_id: next_id,
                    }),
                    TransitionTarget::EndBlock(res) => {
                        self.finish_block_with_result(block, &mut st, &res, private_values, now)
                    }
                }
            }
            other => Err(WorkflowError::invalid(format!(
                "unexpected task step outcome: {other:?}"
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn step_once_interactive<P: DriverPort>(
        &mut self,
        block: &ServerBlock,
        st: &mut PersistedDriverState,
        port: &mut P,
        tracked_files: &[String],
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<DriverOutcome> {
        let applied_actions = self.apply_pending_card_actions(&block.run_id, now)?;
        if !applied_actions.is_empty() {
            if let Some(fresh_st) = load_driver_state(self.conn, &block.run_id)? {
                *st = fresh_st;
            }
        }
        if let Some(end_word) = st.pending_end_result.clone() {
            return self.finish_block_with_result(block, st, &end_word, private_values, now);
        }
        let Some(top_frame) = st.frames.last().cloned() else {
            return Err(WorkflowError::invalid(
                "driver state has no active frame and no pending end result",
            ));
        };
        let map = Self::current_map(block, &top_frame.map_name)?;
        let (stage_idx, stage) = Self::find_stage(map, &top_frame.stage_id)?;
        let kind = stage
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if kind != "ask" {
            return self.step_once(
                block,
                st,
                port,
                private_values,
                server_caps,
                where_checked_this_session,
                old_ai_confirmed_gone,
                now,
            );
        }

        let canonical_step = Self::canonical_step_name(st, &top_frame);
        let raw_qid = stage
            .get("question")
            .and_then(Value::as_str)
            .unwrap_or(&top_frame.stage_id);
        let qid = super::safety::scan_and_clean(raw_qid, private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text;
        let reads_owned = Self::resolve_read_step_names(
            self.conn,
            &block.run_id,
            &st.block_id,
            &top_frame.map_name,
            stage,
            &canonical_step,
        )?;
        let stage_who = stage.get("who").and_then(Value::as_str).unwrap_or("person");
        let single_snapshot = super::service_ipc::compute_live_work_and_changed_files_snapshot(
            self.conn,
            &block.run_id,
            &reads_owned,
            tracked_files,
            private_values,
        )?;
        let tracked_files_showable = single_snapshot.all_showable;
        let work_showable_for_stage = self.fault_skip_unshowable_yes_strip()
            || (port.work_is_showable(&block.run_id, stage) && tracked_files_showable);

        // M5 + Item 11: check for an already-open matching card BEFORE re-asking Level or the
        // Orchestrator, so an open card is returned immediately without re-invoking the AI.
        if let Some(existing_id) = super::service_ipc::find_matching_open_flow_card(
            self.conn,
            &block.run_id,
            &qid,
            &canonical_step,
            &reads_owned,
            tracked_files,
            work_showable_for_stage,
        )? {
            return Ok(DriverOutcome::WaitingForCard {
                card_id: existing_id,
                question_id: qid,
            });
        }

        // Item 10, S6 & R8:
        // - `by_level`: route through `step_once_with_files` using the exact same `tracked_files`;
        //   if refused (`RefusedNeedsPerson`), fall through and open the person card for this step.
        // - `orchestrator` (R8): a person card with the Orchestrator's choices is NOT in the form.
        //   When work is unshowable, already handed over, or an open point blocks the Orchestrator's
        //   non-going-back choice, ALWAYS take the stage's `handover` route to the person's own
        //   question (never open a person card with the Orchestrator's choices).
        if stage_who == "orchestrator" {
            let mut take_handover_now = !work_showable_for_stage
                || super::orchestrator_boundary::is_handed_over(self.conn, &block.run_id)?;
            if !take_handover_now {
                match self.step_once_with_files(
                    block,
                    st,
                    port,
                    tracked_files,
                    private_values,
                    server_caps,
                    where_checked_this_session,
                    old_ai_confirmed_gone,
                    now,
                )? {
                    DriverOutcome::AskNotAccepted(
                        AnswerOutcome::RefusedNeedsPerson { .. } | AnswerOutcome::RefusedUnshowable,
                    ) => {
                        take_handover_now = true;
                    }
                    other => return Ok(other),
                }
            }
            if take_handover_now {
                let handover_opt =
                    stage
                        .get("handover")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            WorkflowError::invalid(
                                "orchestrator ask stage missing `handover` route for handover",
                            )
                        })?;
                let (next_st, _label, target) = Self::compute_transition(
                    block,
                    st,
                    map,
                    &top_frame.map_name,
                    stage_idx,
                    stage,
                    handover_opt,
                )?;
                global_run_locks().with_lock(&block.run_id, || -> Result<()> {
                    let tx = self
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    tx.execute(
                        "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
                         VALUES (?1, 'handover', ?2)",
                        params![block.run_id, now],
                    )?;
                    save_driver_state_in_tx(&tx, &next_st, now)?;
                    tx.commit()?;
                    Ok(())
                })?;
                *st = next_st;
                return match target {
                    TransitionTarget::NextStage(next_id) => Ok(DriverOutcome::Stepped {
                        next_stage_id: next_id,
                    }),
                    TransitionTarget::EndBlock(res) => {
                        self.finish_block_with_result(block, st, &res, private_values, now)
                    }
                };
            }
        } else if stage_who == "by_level" && work_showable_for_stage {
            match self.step_once_with_files(
                block,
                st,
                port,
                tracked_files,
                private_values,
                server_caps,
                where_checked_this_session,
                old_ai_confirmed_gone,
                now,
            )? {
                DriverOutcome::AskNotAccepted(AnswerOutcome::RefusedNeedsPerson { .. }) => {
                    // Fall through and open the person card for this question.
                }
                other => return Ok(other),
            }
        }

        let gate_blocked = {
            let mut runner = make_runner!(self);
            let out = runner.check_pre_step_gate(
                &block.run_id,
                &canonical_step,
                server_caps,
                where_checked_this_session,
                old_ai_confirmed_gone,
            )?;
            self.observed
                .extend(runner.observed_events().iter().cloned());
            out
        };
        if let Some(RunnerStepOutcome::BlockedByGate(dec)) = gate_blocked {
            return Ok(DriverOutcome::BlockedByGate(dec));
        }

        let mut headings_in_work: Vec<(String, String)> = Vec::new();
        let _ = Self::compute_reads_snapshot(
            self.conn,
            &block.run_id,
            &reads_owned,
            Some(&mut headings_in_work),
        )?;
        let text_entry = block.texts.get(raw_qid);
        let requested_sections: Vec<&str> = text_entry
            .and_then(|t| t.get("sections"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let cleaned_sections = super::safety::lookup_and_clean_sections(
            &requested_sections,
            &headings_in_work,
            private_values,
        )?;
        let rendered_sections_val: Value = cleaned_sections
            .iter()
            .map(|(h, b)| serde_json::json!({ "heading": h, "body": b }))
            .collect();

        // M3: look up step title ONLY when `canonical_id` belongs to the current block/map
        // (never matching a bare stage name from another block).
        let stage_title_for = |canonical_id: &str| -> String {
            let bare = canonical_id.rsplit('/').next().unwrap_or(canonical_id);
            let expected_canon = if top_frame.map_name == "inside" {
                format!("{}/{bare}", st.block_id)
            } else {
                format!("{}/{}/{bare}", st.block_id, top_frame.map_name)
            };
            if canonical_id != expected_canon {
                return canonical_id.to_owned();
            }
            map.get("stages")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|s| s.get("stage_id").and_then(Value::as_str) == Some(bare))
                })
                .and_then(|s| s.get("title").and_then(Value::as_str))
                .map(str::to_owned)
                .unwrap_or_else(|| canonical_id.to_owned())
        };

        // Item 8, Item 0, M3, S8: assemble real work items (with step titles) + "not made"
        // markers + changed files list + cleaned flow words + unfolded status line + open points.
        let mut work_items_json: Vec<Value> = Vec::new();
        let mut not_made_steps: Vec<String> = Vec::new();
        if reads_owned.is_empty() {
            for saved in
                super::safety::list_all_latest_versions_oldest_first(self.conn, &block.run_id)?
            {
                work_items_json.push(serde_json::json!({
                    "step_id": saved.step_id,
                    "title": stage_title_for(&saved.step_id),
                    "content": saved.text,
                    "version": saved.version,
                    "is_only_a_part": saved.is_only_a_part,
                }));
            }
        } else {
            for rstep in &reads_owned {
                if let Some(saved) = super::safety::latest_version(self.conn, &block.run_id, rstep)?
                {
                    work_items_json.push(serde_json::json!({
                        "step_id": saved.step_id,
                        "title": stage_title_for(&saved.step_id),
                        "content": saved.text,
                        "version": saved.version,
                        "is_only_a_part": saved.is_only_a_part,
                    }));
                } else {
                    not_made_steps.push(stage_title_for(rstep));
                }
            }
        }
        // R7 / S8 / X11: reuse the single snapshot read above so the card displays the EXACT
        // bytes hashed into `shown_digest` and keeps `changed_files` visible even when unshowable.
        let changed_files_json: Vec<Value> = single_snapshot.changed_files;

        let live_points_full: Vec<open_points::OpenPoint> =
            open_points::list_points(self.conn, &block.run_id)?
                .into_iter()
                .filter(|p| p.is_open())
                .collect();
        let points_summary = open_points::build_card_points_summary(self.conn, &block.run_id);
        let open_points_display: Vec<Value> = live_points_full
            .iter()
            .map(|p| {
                serde_json::json!({
                    "point_id": p.point_id,
                    "kind": open_points::kind_as_str(p.kind),
                    "version": p.subject_version,
                    "reason": p.reason,
                    "showable": p.showable,
                })
            })
            .collect();

        let raw_question_text = text_entry
            .and_then(|t| {
                t.get("text")
                    .or_else(|| t.get("question"))
                    .and_then(Value::as_str)
            })
            .or_else(|| stage.get("title").and_then(Value::as_str))
            .unwrap_or(raw_qid);
        // Tests A & G: parse `{place}` spans ONCE on the raw flow text before cleaning/filling,
        // fill live values (including `{who_checked}` after checks pass) at card-show time, and
        // clean AFTER substitution so braces in filled values are never treated as placeholders.
        let mut place_values = std::collections::BTreeMap::new();
        for (k, v) in &block.inputs {
            if let Some(s) = v.as_str() {
                place_values.insert(k.clone(), s.to_owned());
            } else if !v.is_null() {
                place_values.insert(k.clone(), v.to_string());
            }
        }
        for (k, v) in &st.state {
            if let Some(s) = v.as_str() {
                place_values.insert(k.clone(), s.to_owned());
            } else if !v.is_null() {
                place_values.insert(k.clone(), v.to_string());
            }
        }
        if let Ok((_, overall_checked_by)) =
            super::who_checks::summarize_run_checks(self.conn, &block.run_id)
        {
            place_values.insert("who_checked".to_owned(), overall_checked_by.to_owned());
        }
        let question_template = super::placeholders::parse_flow_template(raw_question_text);
        let question_text = super::placeholders::render_flow_template(
            &question_template,
            &place_values,
            private_values,
        )?;
        let buttons = Self::classify_ask_buttons(
            block,
            st,
            map,
            &top_frame.map_name,
            stage_idx,
            stage,
            text_entry,
            work_showable_for_stage,
            &reads_owned,
            tracked_files,
            private_values,
        )?;
        let buttons_display: Vec<Value> = buttons
            .iter()
            .map(|b| {
                serde_json::json!({
                    "id": b.id,
                    "label": b.label,
                    "app_word": b.app_word,
                    "is_yes": b.is_yes,
                    "is_no": b.is_no,
                    "takes_words": b.takes_words,
                })
            })
            .collect();
        let raw_display = serde_json::json!({
            "card_kind": "flow_question",
            "stage_id": top_frame.stage_id,
            "question": question_text,
            "title": stage.get("title").cloned().unwrap_or(Value::Null),
            "status_line": points_summary.status_line,
            "more": text_entry.and_then(|t| t.get("more")).cloned().unwrap_or(Value::Null),
            "options": stage.get("options").cloned().unwrap_or(Value::Null),
            "buttons": buttons_display,
            "work_items": work_items_json,
            "not_made_steps": not_made_steps,
            "changed_files": changed_files_json,
            "open_points": open_points_display,
            "sections": rendered_sections_val,
        });
        let cleaned_display =
            super::safety::clean_json_value_everywhere(&raw_display, private_values)?;
        let offers_tick = !live_points_full.is_empty();
        let card_id = format!("card:{}:{}:{}", block.run_id, qid, uuid::Uuid::new_v4());
        let block_json = serde_json::to_string(block)
            .map_err(|e| WorkflowError::invalid(format!("serialize block: {e}")))?;
        let display_json = cleaned_display.to_string();

        let open_card_spec = super::service_ipc::OpenCardSpec {
            card_id: card_id.clone(),
            run_id: block.run_id.clone(),
            card_kind: "flow_question".into(),
            question_id: qid.clone(),
            step_id: canonical_step,
            computer: block.computer.clone(),
            flow: block.flow.clone(),
            version: block.version.clone(),
            reads: reads_owned,
            tracked_files: tracked_files.to_vec(),
            work_showable: work_showable_for_stage,
            offers_tick,
            buttons,
            block_json: Some(block_json),
            card_display_json: Some(display_json),
        };
        #[cfg(any(test, feature = "test-fixtures"))]
        super::service_ipc::persist_open_card_on_conn_with_faults(
            self.conn,
            open_card_spec,
            private_values,
            self.faults,
            now,
            None,
        )?;
        #[cfg(not(any(test, feature = "test-fixtures")))]
        super::service_ipc::persist_open_card_on_conn(
            self.conn,
            open_card_spec,
            private_values,
            now,
        )?;
        Ok(DriverOutcome::WaitingForCard {
            card_id,
            question_id: qid,
        })
    }

    /// Pure route transition: clones `st`, advances `frames`/`loops`/`state`/`last_chosen_option`
    /// (unwinding completed sub-part frames), and returns `(next_st, next_step_label, target)`
    /// BEFORE any database commit so step writes and driver state commit in ONE transaction.
    fn compute_transition(
        block: &ServerBlock,
        st: &PersistedDriverState,
        map: &Value,
        map_name: &str,
        stage_idx: usize,
        stage: &Value,
        chosen_option: &str,
    ) -> Result<(PersistedDriverState, String, TransitionTarget)> {
        let routes = stage
            .get("routes")
            .and_then(Value::as_object)
            .ok_or_else(|| WorkflowError::invalid("stage missing routes object"))?;
        let stage_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let route_val = routes.get(chosen_option).ok_or_else(|| {
            WorkflowError::invalid(format!(
                "stage `{stage_id}` has no route for option `{chosen_option}`"
            ))
        })?;
        Self::compute_transition_with_route(
            block,
            st,
            map,
            map_name,
            stage_idx,
            route_val,
            Some(chosen_option),
        )
    }

    fn compute_transition_with_route(
        block: &ServerBlock,
        st: &PersistedDriverState,
        map: &Value,
        map_name: &str,
        stage_idx: usize,
        route_val: &Value,
        chosen_option: Option<&str>,
    ) -> Result<(PersistedDriverState, String, TransitionTarget)> {
        let mut next_st = st.clone();
        if let Some(opt) = chosen_option {
            next_st.last_chosen_option = Some(opt.to_owned());
            next_st.last_app_action = None;
        }
        next_st.last_partial_option = None;
        let mut target =
            Self::resolve_route(route_val, map, map_name, stage_idx, block, &mut next_st)?;

        loop {
            match target {
                RouteTarget::Goto(next_id) => {
                    if let Some(last) = next_st.frames.last_mut() {
                        last.stage_id = next_id.clone();
                    }
                    next_st.pending_end_result = None;
                    return Ok((
                        next_st,
                        next_id.clone(),
                        TransitionTarget::NextStage(next_id),
                    ));
                }
                RouteTarget::EndFrame(result_word) => {
                    next_st.frames.pop();
                    if let Some(parent_frame) = next_st.frames.last().cloned() {
                        let pmap = Self::current_map(block, &parent_frame.map_name)?;
                        let (pidx, pstage) = Self::find_stage(pmap, &parent_frame.stage_id)?;
                        let proutes = pstage
                            .get("routes")
                            .and_then(Value::as_object)
                            .ok_or_else(|| WorkflowError::invalid("part caller missing routes"))?;
                        let proute = proutes.get(&result_word).ok_or_else(|| {
                            WorkflowError::invalid(format!(
                                "part caller `{}` has no route for ending `{result_word}`",
                                parent_frame.stage_id
                            ))
                        })?;
                        target = Self::resolve_route(
                            proute,
                            pmap,
                            &parent_frame.map_name,
                            pidx,
                            block,
                            &mut next_st,
                        )?;
                        continue;
                    }
                    next_st.pending_end_result = Some(result_word.clone());
                    let label = format!("end:{result_word}");
                    return Ok((next_st, label, TransitionTarget::EndBlock(result_word)));
                }
            }
        }
    }

    fn finish_block_with_result(
        &mut self,
        block: &ServerBlock,
        st: &mut PersistedDriverState,
        result_word: &str,
        private_values: &[String],
        now: &str,
    ) -> Result<DriverOutcome> {
        let ends_as_done = block.ends_as_done.iter().any(|r| r == result_word);
        let meta = BlockReportMeta {
            computer: &block.computer,
            flow: &block.flow,
            version: &block.version,
            block_id: &st.block_id,
            number: block.number,
            result: result_word,
            state: Value::Object(st.state.clone()),
            ends_as_done,
        };
        let rep_out = {
            let mut runner = make_runner!(self);
            let out =
                runner.prepare_block_report(&block.run_id, &meta, vec![], private_values, now)?;
            self.observed
                .extend(runner.observed_events().iter().cloned());
            out
        };
        match rep_out {
            RunnerStepOutcome::ReadyToReport {
                report_json,
                result,
                partial_steps,
                missing_steps,
            } => {
                st.pending_end_result = None;
                save_driver_state(self.conn, st, now)?;
                Ok(DriverOutcome::BlockReportReady {
                    result,
                    report_json,
                    partial_steps,
                    missing_steps,
                })
            }
            RunnerStepOutcome::NeedsPointsCard {
                open_point_ids,
                partial_steps,
            } => {
                // Keep `pending_end_result` on disk so resuming after the points card goes
                // straight to the same block report instead of restarting the block.
                st.pending_end_result = Some(result_word.to_owned());
                save_driver_state(self.conn, st, now)?;
                Ok(DriverOutcome::NeedsPointsCard {
                    open_point_ids,
                    partial_steps,
                })
            }
            RunnerStepOutcome::BlockedByGate(dec) => Ok(DriverOutcome::BlockedByGate(dec)),
            _ => Err(WorkflowError::invalid(
                "unexpected prepare_block_report outcome",
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn step_once<P: DriverPort>(
        &mut self,
        block: &ServerBlock,
        st: &mut PersistedDriverState,
        port: &mut P,
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<DriverOutcome> {
        let port_files = st
            .frames
            .last()
            .and_then(|f| {
                Self::current_map(block, &f.map_name)
                    .ok()
                    .and_then(|m| Self::find_stage(m, &f.stage_id).ok())
            })
            .map(|(_, s)| port.tracked_files(&block.run_id, s))
            .unwrap_or_default();
        self.step_once_with_files(
            block,
            st,
            port,
            &port_files,
            private_values,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn step_once_with_files<P: DriverPort>(
        &mut self,
        block: &ServerBlock,
        st: &mut PersistedDriverState,
        port: &mut P,
        tracked_files: &[String],
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<DriverOutcome> {
        // If the block already reached its exit and is waiting on the points card or final report,
        // resume straight to `finish_block_with_result` (never re-running earlier stages).
        if let Some(pending_res) = st.pending_end_result.clone() {
            let gate_blocked = {
                let mut runner = make_runner!(self);
                let out = runner.check_pre_step_gate(
                    &block.run_id,
                    &st.block_id,
                    server_caps,
                    where_checked_this_session,
                    old_ai_confirmed_gone,
                )?;
                self.observed
                    .extend(runner.observed_events().iter().cloned());
                out
            };
            if let Some(RunnerStepOutcome::BlockedByGate(dec)) = gate_blocked {
                return Ok(DriverOutcome::BlockedByGate(dec));
            }
            return self.finish_block_with_result(block, st, &pending_res, private_values, now);
        }

        let Some(top_frame) = st.frames.last().cloned() else {
            return Err(WorkflowError::invalid("driver has no active frame"));
        };
        let map = Self::current_map(block, &top_frame.map_name)?;
        let (stage_idx, stage) = Self::find_stage(map, &top_frame.stage_id)?;

        // Check if this stage invokes a named sub-part (`"part": "<name>"`).
        if let Some(part_name) = stage.get("part").and_then(Value::as_str) {
            let gate_blocked = {
                let mut runner = make_runner!(self);
                let out = runner.check_pre_step_gate(
                    &block.run_id,
                    &top_frame.stage_id,
                    server_caps,
                    where_checked_this_session,
                    old_ai_confirmed_gone,
                )?;
                self.observed
                    .extend(runner.observed_events().iter().cloned());
                out
            };
            if let Some(RunnerStepOutcome::BlockedByGate(dec)) = gate_blocked {
                return Ok(DriverOutcome::BlockedByGate(dec));
            }
            let part_map = Self::current_map(block, part_name)?;
            let first = part_map
                .pointer("/stages/0/stage_id")
                .and_then(Value::as_str)
                .ok_or_else(|| WorkflowError::invalid("part missing stages[0]"))?
                .to_owned();
            st.frames.push(DriverFrame {
                map_name: part_name.to_owned(),
                stage_id: first.clone(),
            });
            save_driver_state(self.conn, st, now)?;
            return Ok(DriverOutcome::Stepped {
                next_stage_id: first,
            });
        }

        let canonical_step = Self::canonical_step_name(st, &top_frame);
        let kind = stage
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("unknown");

        match kind {
            "task" | "check" => {
                let is_check = kind == "check"
                    || stage.get("check").is_some()
                    || stage.get("work").and_then(Value::as_str) == Some("review");
                self.start_seq += 1;
                let start_id = format!(
                    "{}:b{}:s{}:{}",
                    block.run_id,
                    block.number,
                    self.start_seq,
                    uuid::Uuid::new_v4()
                );
                let reads_owned = Self::resolve_read_step_names(
                    self.conn,
                    &block.run_id,
                    &st.block_id,
                    &top_frame.map_name,
                    stage,
                    &canonical_step,
                )?;
                let review_reads = Self::resolve_review_subject_step_names(
                    self.conn,
                    block,
                    &st.block_id,
                    stage,
                    &reads_owned,
                );
                let reads_refs: Vec<&str> = reads_owned.iter().map(String::as_str).collect();
                let done_when_str = stage.get("done_when").and_then(Value::as_str);
                let done_when_doc = done_when_str == Some("document");
                // CONTRACT line 71: `max_retries_after_first` retries after the first try =>
                // `total_starts = max_retries_after_first + 1` starts in all (default 2 => 3).
                let total_starts = port.max_retries_after_first().saturating_add(1).max(1);
                let stage_brief = stage.get("brief").and_then(Value::as_str);
                let role = stage.get("role").and_then(Value::as_str);
                let uses_skills: Vec<String> = stage
                    .get("uses")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let acceptance_checks: Vec<String> = stage
                    .get("acceptance_checks")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let request_text = block
                    .inputs
                    .get("request")
                    .and_then(Value::as_str)
                    .or_else(|| block.inputs.get("prompt").and_then(Value::as_str));
                let own_last_result = if is_check {
                    None
                } else {
                    super::safety::latest_version(self.conn, &block.run_id, &canonical_step)?
                        .map(|v| v.text)
                };
                let may_read_project = stage
                    .get("allowed_tools")
                    .or_else(|| stage.get("tools"))
                    .and_then(Value::as_array)
                    .is_some_and(|a| {
                        a.iter().filter_map(Value::as_str).any(|t| {
                            matches!(
                                t,
                                "read"
                                    | "edit"
                                    | "run"
                                    | "read_files"
                                    | "edit_files"
                                    | "run_commands"
                                    | "git"
                            )
                        })
                    });

                // Valid option words declared on this stage (`stage["options"]`).
                let valid_options: Vec<String> = stage
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();

                // Clean the stage JSON through the single outbound cleaner BEFORE handing it to
                // the port (for pre-start lookup, project areas, changed files, and task execution).
                let mut cleaned_stage =
                    super::safety::clean_json_value_everywhere(stage, private_values)?;
                if let Some(obj) = cleaned_stage.as_object_mut() {
                    obj.insert("__canonical_step".into(), json!(canonical_step));
                }

                // Pull real pre-start facts from the port; unknown (`None`) fails closed directly
                // without constructing any synthetic `PreStartInput`. Override `step_id` with the
                // driver's canonical `box/step` name so results/tries/open points never collide.
                let Some(mut pre) =
                    port.pre_start_input_with_reads(&block.run_id, &cleaned_stage, &review_reads)
                else {
                    if let Some(reason) =
                        port.provider_waiting_reason(&block.run_id, &cleaned_stage)
                    {
                        return Ok(DriverOutcome::WaitingForProvider { reason });
                    }
                    return Ok(DriverOutcome::PreStartBlocked(
                        PreStartDecision::ShowStartCard(StartCard::simple(
                            "pre-start facts are unavailable for this AI step".to_owned(),
                            vec![StartCardButton::ChooseAnotherAi, StartCardButton::EndTheRun],
                            true,
                        )),
                    ));
                };
                if pre.account_id.is_none() {
                    if let Some(req) = port.who_checks_card_request(&block.run_id, &cleaned_stage) {
                        let dec = match req {
                            WhoChecksCardRequest::ShowCard {
                                reason,
                                is_check_step,
                                project_id,
                                subject_version_key,
                            } => PreStartDecision::ShowWhoChecksCard {
                                reason,
                                is_check_step,
                                project_id,
                                subject_version_key,
                            },
                            WhoChecksCardRequest::PersonChecks => PreStartDecision::PersonChecks {
                                stage_id: canonical_step.clone(),
                            },
                        };
                        return Ok(DriverOutcome::PreStartBlocked(dec));
                    }
                    if let Some(reason) =
                        port.provider_waiting_reason(&block.run_id, &cleaned_stage)
                    {
                        return Ok(DriverOutcome::WaitingForProvider { reason });
                    }
                    if let Some(reason) = port.no_ai_usable_reason(&block.run_id, &cleaned_stage) {
                        return Ok(DriverOutcome::PreStartBlocked(
                            PreStartDecision::ShowStartCard(StartCard::simple(
                                reason,
                                vec![StartCardButton::EndTheRun],
                                true,
                            )),
                        ));
                    }
                }
                pre.step_id = canonical_step.clone();

                // Load ALL recorded person's words newest-first with question & choice context
                // (CONTRACT lines 299 & 305: person's words remain visible to every subsequent
                // step, never disappearing after one AI start).
                let all_words = super::choice_with_words::list_all_person_words_newest_first(
                    self.conn,
                    &block.run_id,
                )?;
                let person_words_newest_first: Vec<String> = all_words
                    .into_iter()
                    .map(|(qid, choice, w)| format!("[question {qid}, choice {choice}] {w}"))
                    .collect();
                let pending_word_ids: Vec<String> =
                    super::choice_with_words::undelivered_words(self.conn, &block.run_id)?
                        .into_iter()
                        .map(|(id, _)| id)
                        .collect();

                let project_areas = port.project_areas_summary(&block.run_id, &cleaned_stage);
                let changed_files = if is_check {
                    port.changed_files_summary(&block.run_id, &cleaned_stage)
                } else {
                    None
                };

                let stage_options: Vec<String> = stage
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let partly_options: Vec<String> = stage
                    .get("partly")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();

                let state_entries: Vec<(String, Value, Value)> = stage
                    .get("reads_state")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        let decls = block.definition.get("state").and_then(Value::as_object);
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(|field| {
                                let decl = decls
                                    .and_then(|d| d.get(field))
                                    .or_else(|| st.known_state_declarations.get(field))
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                let val = st.state.get(field).cloned().unwrap_or(Value::Null);
                                (field.to_owned(), decl, val)
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let extra_brief = step_progress::ExtraBriefInputs {
                    stage_brief,
                    role,
                    uses_skills: &uses_skills,
                    done_when: done_when_str,
                    acceptance_checks: &acceptance_checks,
                    request_text,
                    own_last_result: own_last_result.as_deref(),
                    is_check,
                    changed_files_summary: changed_files.as_deref(),
                    may_read_project,
                    stage_options: &stage_options,
                    partly_options: &partly_options,
                    state_entries: &state_entries,
                };

                let split_fault = self.fault_split_driver_state_write();
                let chosen_override: std::cell::RefCell<Option<String>> =
                    std::cell::RefCell::new(None);
                let mut committed_transition: Option<(PersistedDriverState, TransitionTarget)> =
                    None;
                let mut partial_st_saved: Option<PersistedDriverState> = None;

                let is_check_stage = stage.get("check").is_some()
                    || stage.get("work").and_then(Value::as_str) == Some("review");
                let sync_checker_info = if is_check_stage {
                    port.selected_checker_info(&block.run_id, &cleaned_stage)
                } else {
                    None
                };
                let mut sync_check_subjects: Vec<(String, u32, String)> = Vec::new();
                if is_check_stage {
                    if review_reads.is_empty() {
                        if let Ok(all) =
                            safety::list_all_latest_versions_oldest_first(self.conn, &block.run_id)
                        {
                            for saved in all {
                                sync_check_subjects.push((
                                    saved.step_id,
                                    saved.version,
                                    saved.sha256,
                                ));
                            }
                        }
                    } else {
                        for step in &review_reads {
                            let bare = step.rsplit('/').next().unwrap_or(step.as_str());
                            let found = safety::latest_version(self.conn, &block.run_id, step)
                                .ok()
                                .flatten()
                                .or_else(|| {
                                    safety::latest_version(self.conn, &block.run_id, bare)
                                        .ok()
                                        .flatten()
                                });
                            if let Some(saved) = found {
                                sync_check_subjects.push((
                                    saved.step_id,
                                    saved.version,
                                    saved.sha256,
                                ));
                            }
                        }
                    }
                }

                let step_out = {
                    let mut runner = make_runner!(self);
                    let out = runner.run_ai_task_step_with_tx_hook(
                        &block.run_id,
                        &start_id,
                        &pre,
                        &extra_brief,
                        &reads_refs,
                        done_when_doc,
                        total_starts,
                        &person_words_newest_first,
                        project_areas.as_deref(),
                        private_values,
                        server_caps,
                        where_checked_this_session,
                        old_ai_confirmed_gone,
                        now,
                        |brief| {
                            let (reply, opt) = port.run_task(&cleaned_stage, brief);
                            let (norm_reply, norm_opt) =
                                Self::normalize_ai_step_reply(stage, &valid_options, reply, opt);
                            *chosen_override.borrow_mut() = norm_opt;
                            norm_reply
                        },
                        |tx, default_route_key| {
                            let opt_owned = chosen_override.borrow().clone();
                            let opt = if matches!(default_route_key, "done" | "a_part") {
                                opt_owned.as_deref().unwrap_or(default_route_key)
                            } else {
                                default_route_key
                            };
                            if default_route_key == "a_part" {
                                // R4 (CONTRACT lines 180–182): NEVER advance on `OnlyAPart`.
                                // Stay at this exact step with `last_partial_option` persisted so
                                // the step retries once by itself and only `"Take the part"` on
                                // the card takes `opt`'s route from this step.
                                let mut stayed_st = st.clone();
                                stayed_st.last_partial_option =
                                    Some(format!("{canonical_step}::{opt}"));
                                if !split_fault {
                                    save_driver_state_in_tx(tx, &stayed_st, now)?;
                                }
                                partial_st_saved = Some(stayed_st);
                                return Ok(());
                            }
                            let (mut next_st, _label, target) = Self::compute_transition(
                                block,
                                st,
                                map,
                                &top_frame.map_name,
                                stage_idx,
                                stage,
                                opt,
                            )?;
                            Self::record_ai_check_outcome_in_tx(
                                tx,
                                &block.run_id,
                                &canonical_step,
                                &start_id,
                                stage,
                                sync_checker_info.as_ref(),
                                &sync_check_subjects,
                                opt,
                                now,
                            )?;
                            next_st.last_partial_option = None;
                            if !split_fault {
                                save_driver_state_in_tx(tx, &next_st, now)?;
                            }
                            committed_transition = Some((next_st, target));
                            Ok(())
                        },
                    )?;
                    self.observed
                        .extend(runner.observed_events().iter().cloned());
                    out
                };

                // Mark pending words delivered once the AI actually ran and received them.
                if !pending_word_ids.is_empty()
                    && matches!(
                        step_out,
                        RunnerStepOutcome::StepSaved { .. }
                            | RunnerStepOutcome::StepPartialRetryOrCard { .. }
                            | RunnerStepOutcome::StepBlocked { .. }
                            | RunnerStepOutcome::StepRetryOrFailedCard { .. }
                    )
                {
                    let _ = super::choice_with_words::mark_words_delivered_to_ai(
                        self.conn,
                        &block.run_id,
                        &pending_word_ids,
                    );
                }

                match step_out {
                    RunnerStepOutcome::BlockedByGate(dec) => Ok(DriverOutcome::BlockedByGate(dec)),
                    RunnerStepOutcome::PreStartBlocked(mut dec) => {
                        if let PreStartDecision::ShowStartCard(ref mut card) = dec {
                            if let Some((aid, mdl)) =
                                port.selected_ai_identity(&block.run_id, &cleaned_stage)
                            {
                                if card.account_id.is_none() {
                                    card.account_id = Some(aid);
                                }
                                if card.model.is_none() {
                                    card.model = Some(mdl);
                                }
                            }
                            if !port.has_other_ai_to_choose(&block.run_id, &cleaned_stage) {
                                card.buttons
                                    .retain(|b| !matches!(b, StartCardButton::ChooseAnotherAi));
                            }
                        }
                        Ok(DriverOutcome::PreStartBlocked(dec))
                    }
                    RunnerStepOutcome::BriefTooLong {
                        total_bytes,
                        max_bytes,
                    } => {
                        let has_other_ai =
                            port.has_other_ai_to_choose(&block.run_id, &cleaned_stage);
                        let selected_ai = port.selected_ai_identity(&block.run_id, &cleaned_stage);
                        Ok(DriverOutcome::BriefTooLong {
                            total_bytes,
                            max_bytes,
                            has_other_ai,
                            account_id: selected_ai.as_ref().map(|(a, _)| a.clone()),
                            model: selected_ai.as_ref().map(|(_, m)| m.clone()),
                        })
                    }
                    RunnerStepOutcome::ResultIgnoredAfterWithdrawal {
                        saved_artifacts_summary,
                    } => Ok(DriverOutcome::ResultIgnoredAfterWithdrawal {
                        saved_artifacts_summary,
                    }),
                    RunnerStepOutcome::StepPartialRetryOrCard {
                        try_count,
                        cap_reached,
                        ..
                    } => {
                        if split_fault {
                            return Err(WorkflowError::invalid(
                                "simulated crash between partial result write and driver state write",
                            ));
                        }
                        if let Some(stayed) = partial_st_saved {
                            *st = stayed;
                        }
                        if cap_reached {
                            Ok(DriverOutcome::NeedsFailedStepCard {
                                stage_id: canonical_step,
                                try_count,
                                last_reason: Some("step made only a part".to_owned()),
                            })
                        } else {
                            Ok(DriverOutcome::StepRetryScheduled {
                                stage_id: canonical_step,
                                try_count,
                            })
                        }
                    }
                    RunnerStepOutcome::WaitingForProvider { reason } => {
                        Ok(DriverOutcome::WaitingForProvider { reason })
                    }
                    RunnerStepOutcome::StepNeedsCard { reason } => {
                        let has_other_ai =
                            port.has_other_ai_to_choose(&block.run_id, &cleaned_stage);
                        let selected_ai = port.selected_ai_identity(&block.run_id, &cleaned_stage);
                        Ok(DriverOutcome::StepNeedsCard {
                            reason,
                            has_other_ai,
                            account_id: selected_ai.as_ref().map(|(a, _)| a.clone()),
                            model: selected_ai.as_ref().map(|(_, m)| m.clone()),
                        })
                    }
                    RunnerStepOutcome::StepRetryOrFailedCard {
                        try_count,
                        cap_reached,
                    } => {
                        if cap_reached {
                            let last_reason = step_progress::get_step_try_state(
                                self.conn,
                                &block.run_id,
                                &canonical_step,
                            )?
                            .last_failed_reason;
                            Ok(DriverOutcome::NeedsFailedStepCard {
                                stage_id: canonical_step,
                                try_count,
                                last_reason,
                            })
                        } else {
                            Ok(DriverOutcome::StepRetryScheduled {
                                stage_id: canonical_step,
                                try_count,
                            })
                        }
                    }
                    RunnerStepOutcome::StepSaved { .. } | RunnerStepOutcome::StepBlocked { .. } => {
                        if split_fault {
                            return Err(WorkflowError::invalid(
                                "simulated crash between task result write and driver state write",
                            ));
                        }
                        let (next_st, target) = committed_transition.ok_or_else(|| {
                            WorkflowError::invalid("missing committed task transition")
                        })?;
                        *st = next_st;
                        match target {
                            TransitionTarget::NextStage(next_id) => Ok(DriverOutcome::Stepped {
                                next_stage_id: next_id,
                            }),
                            TransitionTarget::EndBlock(res) => {
                                self.finish_block_with_result(block, st, &res, private_values, now)
                            }
                        }
                    }
                    other => Err(WorkflowError::invalid(format!(
                        "unexpected task step outcome: {other:?}"
                    ))),
                }
            }
            "ask" => {
                // Single pre-step gate MUST run BEFORE presenting the card or collecting an answer.
                let gate_blocked = {
                    let mut runner = make_runner!(self);
                    let out = runner.check_pre_step_gate(
                        &block.run_id,
                        &canonical_step,
                        server_caps,
                        where_checked_this_session,
                        old_ai_confirmed_gone,
                    )?;
                    self.observed
                        .extend(runner.observed_events().iter().cloned());
                    out
                };
                if let Some(RunnerStepOutcome::BlockedByGate(dec)) = gate_blocked {
                    return Ok(DriverOutcome::BlockedByGate(dec));
                }

                let raw_qid = stage
                    .get("question")
                    .and_then(Value::as_str)
                    .unwrap_or(&top_frame.stage_id);
                let qid = super::safety::scan_and_clean(raw_qid, private_values)
                    .map_err(|e| WorkflowError::invalid(e.reason))?
                    .text;
                let no_opts: Vec<String> = stage
                    .get("no")
                    .and_then(Value::as_str)
                    .map(|s| vec![s.to_owned()])
                    .unwrap_or_default();

                // Read REAL open points from SQLite; if unreadable, fail closed with the
                // "Try again" / "End the run" card rather than silently assuming none are open.
                let shown_open_points: Vec<OpenPointSnapshot> =
                    match open_points::list_points(self.conn, &block.run_id) {
                        Ok(pts) => pts
                            .into_iter()
                            .filter(|p| p.is_open())
                            .map(|p| OpenPointSnapshot {
                                point_id: p.point_id,
                                kind: p.kind,
                                version: p.subject_version,
                            })
                            .collect(),
                        Err(_) => {
                            return Ok(DriverOutcome::PreStartBlocked(
                                PreStartDecision::ShowStartCard(StartCard::simple(
                                    "open points cannot be read right now".to_owned(),
                                    vec![StartCardButton::TryAgain, StartCardButton::EndTheRun],
                                    false,
                                )),
                            ));
                        }
                    };

                // Load REAL shown version/digest across ALL `reads` steps (resolved to canonical
                // `box/step` names) and extract REAL markdown headings from their saved texts.
                let reads_owned = Self::resolve_read_step_names(
                    self.conn,
                    &block.run_id,
                    &st.block_id,
                    &top_frame.map_name,
                    stage,
                    &canonical_step,
                )?;
                let mut headings_in_work: Vec<(String, String)> = Vec::new();
                let _ = Self::compute_reads_snapshot(
                    self.conn,
                    &block.run_id,
                    &reads_owned,
                    Some(&mut headings_in_work),
                )?;
                let (shown_version, shown_digest, files_readable) =
                    match super::service_ipc::compute_live_work_from_store_and_disk(
                        self.conn,
                        &block.run_id,
                        &reads_owned,
                        tracked_files,
                    )? {
                        Some((v, d)) => (v, d, true),
                        None => (0, String::new(), false),
                    };

                let mut cleaned_stage =
                    super::safety::clean_json_value_everywhere(stage, private_values)?;
                let work_showable =
                    port.work_is_showable(&block.run_id, &cleaned_stage) && files_readable;
                let card = ShownCard {
                    run_id: block.run_id.clone(),
                    question_id: qid.clone(),
                    step_id: canonical_step.clone(),
                    shown_version,
                    shown_digest,
                    work_showable,
                    open_points: shown_open_points,
                    is_points_card: false,
                    tick_default: false,
                };

                // Read `sections` and `more` from `block.texts[raw_qid]` (where valid flows define
                // them), look up sections by ORIGINAL headings from saved `reads` texts, clean both
                // heading and body, and deliver the cleaned sections to BOTH the observer and the
                // UI port (`cleaned_stage["rendered_sections"]`).
                let text_entry = block.texts.get(raw_qid);
                let requested_sections: Vec<&str> = text_entry
                    .and_then(|t| t.get("sections"))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let cleaned_sections = super::safety::lookup_and_clean_sections(
                    &requested_sections,
                    &headings_in_work,
                    private_values,
                )?;
                let rendered_sections_val: Value = cleaned_sections
                    .iter()
                    .map(|(h, b)| serde_json::json!({ "heading": h, "body": b }))
                    .collect();
                if let Some(obj) = cleaned_stage.as_object_mut() {
                    obj.insert("rendered_sections".into(), rendered_sections_val.clone());
                }
                let raw_card_surface = serde_json::json!({
                    "stage_id": top_frame.stage_id,
                    "question": qid,
                    "title": stage.get("title").cloned().unwrap_or(Value::Null),
                    "more": text_entry.and_then(|t| t.get("more")).cloned().unwrap_or(Value::Null),
                    "options": stage.get("options").cloned().unwrap_or(Value::Null),
                    "settings": block.settings,
                    "sections": rendered_sections_val,
                });
                let cleaned_card_surface =
                    super::safety::clean_json_value_everywhere(&raw_card_surface, private_values)?;
                self.observed.push(ObservedEvent::OutboundSurfaceObserved {
                    surface: format!("card:{canonical_step}"),
                    raw_record: cleaned_card_surface.to_string(),
                });

                let buttons_for_card = Self::classify_ask_buttons(
                    block,
                    st,
                    map,
                    &top_frame.map_name,
                    stage_idx,
                    stage,
                    text_entry,
                    work_showable,
                    &reads_owned,
                    tracked_files,
                    private_values,
                )?;
                let mut ans = port.answer_question(&cleaned_stage, &card);
                // Enforce route-derived `is_yes` and reject choices absent from the classified
                // buttons (e.g. a hidden approval when work is unshowable) so no port can bypass
                // unshowable-work or stale-work validation.
                let Some(matched_btn) = buttons_for_card.iter().find(|b| b.id == ans.choice) else {
                    if !work_showable {
                        return Ok(DriverOutcome::AskNotAccepted(
                            AnswerOutcome::RefusedUnshowable,
                        ));
                    }
                    return Err(WorkflowError::invalid(format!(
                        "choice `{}` is not offered on this card",
                        ans.choice
                    )));
                };
                ans.is_yes = matched_btn.is_yes;

                // Read LIVE work snapshot AFTER the answer arrives across ALL `reads` steps.
                // When the port cannot supply a live work snapshot (`None`), unknown MUST take
                // `yes` away (never trust SQLite alone, which cannot see outside file changes).
                let live = if let Some(from_port) =
                    port.live_work_snapshot(&block.run_id, &cleaned_stage)
                {
                    from_port
                } else {
                    let live_open_points: Vec<OpenPointSnapshot> =
                        match open_points::list_points(self.conn, &block.run_id) {
                            Ok(pts) => pts
                                .into_iter()
                                .filter(|p| p.is_open())
                                .map(|p| OpenPointSnapshot {
                                    point_id: p.point_id,
                                    kind: p.kind,
                                    version: p.subject_version,
                                })
                                .collect(),
                            Err(_) => {
                                return Ok(DriverOutcome::PreStartBlocked(
                                    PreStartDecision::ShowStartCard(StartCard::simple(
                                        "open points cannot be read right now".to_owned(),
                                        vec![StartCardButton::TryAgain, StartCardButton::EndTheRun],
                                        false,
                                    )),
                                ));
                            }
                        };
                    let (live_ver, live_dig) = if ans.is_yes || ans.tick_checked {
                        (
                            card.shown_version.saturating_add(1),
                            "live-work-snapshot-unavailable".to_owned(),
                        )
                    } else {
                        Self::compute_reads_snapshot(self.conn, &block.run_id, &reads_owned, None)?
                    };
                    LiveWorkSnapshot {
                        version: live_ver,
                        digest: live_dig,
                        open_points: live_open_points,
                    }
                };

                // R8: when the Orchestrator answers a question while ANY open point exists (either
                // shown or newly opened in `live.open_points`), it may ONLY take a choice that
                // goes back (`app_word == "Work on it again"`, not `is_yes`, no words). Any other
                // choice (including `"Goes on"`, `"Yes"`, or ending the run) is refused so the
                // caller takes `handover` to the person's own question.
                let stage_who = stage.get("who").and_then(Value::as_str).unwrap_or("person");
                if (stage_who == "orchestrator" || ans.answered_by == Answerer::Orchestrator)
                    && (!card.open_points.is_empty() || !live.open_points.is_empty())
                {
                    let goes_back_cleanly = matched_btn.app_word == "Work on it again"
                        && !matched_btn.is_yes
                        && !matched_btn.is_handover
                        && matched_btn.takes_words == "none";
                    if !goes_back_cleanly {
                        return Ok(DriverOutcome::AskNotAccepted(
                            AnswerOutcome::RefusedNeedsPerson {
                                reason: "orchestrator_open_point_requires_handover",
                            },
                        ));
                    }
                }
                let (next_st, real_next_step, target) = Self::compute_transition(
                    block,
                    st,
                    map,
                    &top_frame.map_name,
                    stage_idx,
                    stage,
                    &ans.choice,
                )?;
                let block_json_for_card = serde_json::to_string(block)
                    .map_err(|e| WorkflowError::invalid(format!("serialize block: {e}")))?;
                let prev_state_json_for_card = serde_json::to_string(st)
                    .map_err(|e| WorkflowError::invalid(format!("serialize driver state: {e}")))?;
                let buttons_json_for_card = serde_json::to_string(&buttons_for_card)
                    .map_err(|e| WorkflowError::invalid(format!("serialize buttons: {e}")))?;
                let reads_json_for_card = serde_json::to_string(&reads_owned)
                    .map_err(|e| WorkflowError::invalid(format!("serialize reads: {e}")))?;
                let shown_pts_json_for_card = serde_json::to_string(
                    &card
                        .open_points
                        .iter()
                        .map(|p| {
                            serde_json::json!({
                                "point_id": p.point_id,
                                "kind": open_points::kind_as_str(p.kind),
                                "version": p.version,
                            })
                        })
                        .collect::<Vec<_>>(),
                )
                .map_err(|e| WorkflowError::invalid(format!("serialize shown points: {e}")))?;
                let is_no_choice = no_opts.iter().any(|n| n == &ans.choice);
                let split_fault = self.fault_split_driver_state_write();
                let ask_out = {
                    let mut runner = make_runner!(self);
                    let out = runner.run_ask_step_with_tx_hook(
                        &card,
                        &no_opts,
                        &ans,
                        &live,
                        &real_next_step,
                        false,
                        server_caps,
                        where_checked_this_session,
                        old_ai_confirmed_gone,
                        now,
                        |tx, outcome| {
                            if let Some(raw_words) =
                                ans.words.as_deref().filter(|w| !w.trim().is_empty())
                            {
                                match outcome {
                                    AnswerOutcome::Accepted { .. } => {
                                        let word_id =
                                            format!("{canonical_step}:w:{}", uuid::Uuid::new_v4());
                                        let _ = super::choice_with_words::save_pending_words_in_tx(
                                            tx,
                                            &block.run_id,
                                            &word_id,
                                            &qid,
                                            ans.choice.as_str(),
                                            raw_words,
                                            private_values,
                                            now,
                                        )?;
                                    }
                                    AnswerOutcome::VoidReask { .. } => {
                                        let wish_id =
                                            format!("void-words:{}:{}", qid, uuid::Uuid::new_v4());
                                        super::open_wish::record_open_wish_in_tx(
                                            tx,
                                            &block.run_id,
                                            &wish_id,
                                            raw_words,
                                            None,
                                            false,
                                            private_values,
                                            now,
                                        )?;
                                    }
                                    _ => {}
                                }
                            }
                            if let AnswerOutcome::Accepted {
                                settled_point_ids, ..
                            } = outcome
                            {
                                if is_no_choice {
                                    super::refusals::record_no_to_text(
                                        tx,
                                        &block.run_id,
                                        &qid,
                                        &card.shown_digest,
                                        now,
                                    )?;
                                } else if ans.is_yes && ans.answered_by == Answerer::Person {
                                    super::refusals::clear_text_refusal_by_person_yes(
                                        tx,
                                        &block.run_id,
                                        &qid,
                                    )?;
                                }
                                for pid in settled_point_ids {
                                    tx.execute(
                                        "UPDATE blocks_v1_open_points
                                         SET settled_for_version = subject_version
                                         WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
                                        params![block.run_id, pid],
                                    )?;
                                }
                                // Record an authoritative card row for Person, Level, AND
                                // Orchestrator answers so `blocks_v1.late_no` sees every answer.
                                let settled_json = serde_json::to_string(settled_point_ids)
                                    .map_err(|e| {
                                        WorkflowError::invalid(format!(
                                            "serialize settled points: {e}"
                                        ))
                                    })?;
                                let card_id = format!(
                                    "card:{}:{}:{}",
                                    block.run_id,
                                    qid,
                                    uuid::Uuid::new_v4()
                                );
                                let files_json_for_card = serde_json::to_string(tracked_files)
                                    .map_err(|e| {
                                        WorkflowError::invalid(format!(
                                            "serialize tracked_files: {e}"
                                        ))
                                    })?;
                                tx.execute(
                                    "INSERT INTO blocks_v1_open_cards (
                                        card_id, run_id, card_kind, question_id, step_id,
                                        computer, flow, version, reads_json, tracked_files_json,
                                        shown_version, shown_digest, shown_open_points_json,
                                        work_showable, offers_tick, buttons_json, block_json,
                                        card_display_json, previous_driver_state_json,
                                        settled_point_ids_json, answered, answered_choice,
                                        answered_is_no, answered_by, answered_words,
                                        late_no_needs_words, answered_at, created_at, block_number
                                    ) VALUES (
                                        ?1, ?2, 'flow_question', ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                                        ?10, ?11, ?12, ?13, 0, ?14, ?15, ?16, ?17, ?18,
                                        1, ?19, ?20, ?21, ?22, 0, ?23, ?23, ?24
                                    )",
                                    params![
                                        card_id,
                                        block.run_id,
                                        qid,
                                        canonical_step,
                                        block.computer,
                                        block.flow,
                                        block.version,
                                        reads_json_for_card,
                                        files_json_for_card,
                                        i64::from(card.shown_version),
                                        card.shown_digest,
                                        shown_pts_json_for_card,
                                        i64::from(card.work_showable),
                                        buttons_json_for_card,
                                        block_json_for_card,
                                        cleaned_card_surface.to_string(),
                                        prev_state_json_for_card,
                                        settled_json,
                                        ans.choice,
                                        i64::from(is_no_choice),
                                        ans.answered_by.as_str(),
                                        ans.words.as_deref(),
                                        now,
                                        i64::try_from(block.number).unwrap_or(i64::MAX),
                                    ],
                                )?;
                                // Item 3: every new accepted answer begins with `BegunState::NotBegun`
                                // atomically in the same write so a late-No before the next AI starts
                                // is never treated as already begun.
                                let mut move_st = super::one_move::load_state(tx, &block.run_id)?;
                                move_st.begun = super::one_move::BegunState::NotBegun;
                                super::one_move::save_state(tx, &move_st, now)?;
                                if !split_fault {
                                    save_driver_state_in_tx(tx, &next_st, now)?;
                                }
                            }
                            Ok(())
                        },
                    )?;
                    self.observed
                        .extend(runner.observed_events().iter().cloned());
                    out
                };
                match ask_out {
                    RunnerStepOutcome::BlockedByGate(dec) => Ok(DriverOutcome::BlockedByGate(dec)),
                    RunnerStepOutcome::AskEvaluated(AnswerOutcome::Accepted { .. }) => {
                        if split_fault {
                            return Err(WorkflowError::invalid(
                                "simulated crash between answer write and driver state write",
                            ));
                        }
                        *st = next_st;
                        match target {
                            TransitionTarget::NextStage(next_id) => Ok(DriverOutcome::Stepped {
                                next_stage_id: next_id,
                            }),
                            TransitionTarget::EndBlock(res) => {
                                self.finish_block_with_result(block, st, &res, private_values, now)
                            }
                        }
                    }
                    RunnerStepOutcome::AskEvaluated(other) => {
                        Ok(DriverOutcome::AskNotAccepted(other))
                    }
                    _ => Err(WorkflowError::invalid(
                        "unexpected outcome from run_ask_step",
                    )),
                }
            }
            "look" => {
                // Single pre-step gate check before local look.
                let gate_blocked = {
                    let mut runner = make_runner!(self);
                    let out = runner.check_pre_step_gate(
                        &block.run_id,
                        &canonical_step,
                        server_caps,
                        where_checked_this_session,
                        old_ai_confirmed_gone,
                    )?;
                    self.observed
                        .extend(runner.observed_events().iter().cloned());
                    out
                };
                if let Some(RunnerStepOutcome::BlockedByGate(dec)) = gate_blocked {
                    return Ok(DriverOutcome::BlockedByGate(dec));
                }
                let cleaned_stage =
                    super::safety::clean_json_value_everywhere(stage, private_values)?;
                if let Err(reason) = port.check_look_supported(&cleaned_stage) {
                    return Ok(DriverOutcome::PreStartBlocked(
                        PreStartDecision::ShowStartCard(StartCard::simple(
                            reason,
                            vec![StartCardButton::EndTheRun],
                            true,
                        )),
                    ));
                }
                let (look_text_opt, opt) = port.run_look_with_text(&cleaned_stage);
                // Y10: if a look fails (e.g. git failed) and the stage has no `cannot_tell`,
                // open a card with "Try again" / "End the run" instead of returning an error on
                // every sweep.
                if opt.trim().is_empty() {
                    return Ok(DriverOutcome::PreStartBlocked(
                        PreStartDecision::ShowStartCard(StartCard::simple(
                            format!("Look step `{canonical_step}` could not complete right now."),
                            vec![StartCardButton::TryAgain, StartCardButton::EndTheRun],
                            false,
                        )),
                    ));
                }
                let saved_look_text = look_text_opt.unwrap_or_else(|| opt.clone());
                let (next_st, _label, target) = Self::compute_transition(
                    block,
                    st,
                    map,
                    &top_frame.map_name,
                    stage_idx,
                    stage,
                    &opt,
                )?;
                let split_fault = self.fault_split_driver_state_write();
                global_run_locks().with_lock(&block.run_id, || -> Result<()> {
                    let tx = self
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let _ = super::safety::save_cleaned_version_with_part_flag(
                        &tx,
                        &block.run_id,
                        &canonical_step,
                        &saved_look_text,
                        false,
                        private_values,
                        now,
                    )?;
                    if !split_fault {
                        save_driver_state_in_tx(&tx, &next_st, now)?;
                    }
                    tx.commit()?;
                    Ok(())
                })?;
                if split_fault {
                    return Err(WorkflowError::invalid(
                        "simulated crash between look result write and driver state write",
                    ));
                }
                *st = next_st;
                match target {
                    TransitionTarget::NextStage(next_id) => Ok(DriverOutcome::Stepped {
                        next_stage_id: next_id,
                    }),
                    TransitionTarget::EndBlock(res) => {
                        self.finish_block_with_result(block, st, &res, private_values, now)
                    }
                }
            }
            "record" => {
                // Single pre-step gate check before local record.
                let gate_blocked = {
                    let mut runner = make_runner!(self);
                    let out = runner.check_pre_step_gate(
                        &block.run_id,
                        &canonical_step,
                        server_caps,
                        where_checked_this_session,
                        old_ai_confirmed_gone,
                    )?;
                    self.observed
                        .extend(runner.observed_events().iter().cloned());
                    out
                };
                if let Some(RunnerStepOutcome::BlockedByGate(dec)) = gate_blocked {
                    return Ok(DriverOutcome::BlockedByGate(dec));
                }
                let mut cleaned_stage =
                    super::safety::clean_json_value_everywhere(stage, private_values)?;
                // Y11: pass the question text as it stood on the card (from `block.texts` or the
                // latest answered card) so `record` saves the card's question, not the instruction.
                if let Some(obj) = cleaned_stage.as_object_mut() {
                    let q_from_text = obj
                        .get("question")
                        .and_then(Value::as_str)
                        .and_then(|qid| block.texts.get(qid))
                        .and_then(|t| t.get("question").or_else(|| t.get("title")))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let q_from_card: Option<String> = if q_from_text.is_some() {
                        q_from_text
                    } else {
                        self.conn
                            .query_row(
                                "SELECT card_display_json FROM blocks_v1_open_cards
                                 WHERE run_id = ?1 AND answered = 1
                                 ORDER BY answered_at DESC LIMIT 1",
                                params![&block.run_id],
                                |r| r.get::<_, String>(0),
                            )
                            .optional()?
                            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                            .and_then(|v| {
                                v.get("question")
                                    .or_else(|| v.get("title"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned)
                            })
                    };
                    if let Some(card_q) = q_from_card {
                        if let Ok(cleaned_q) =
                            super::safety::scan_and_clean(&card_q, private_values)
                        {
                            obj.insert("card_question".into(), Value::String(cleaned_q.text));
                        }
                    }
                }
                let (note, opt) = port.run_record(&cleaned_stage);
                let (next_st, _label, target) = Self::compute_transition(
                    block,
                    st,
                    map,
                    &top_frame.map_name,
                    stage_idx,
                    stage,
                    &opt,
                )?;
                let split_fault = self.fault_split_driver_state_write();
                global_run_locks().with_lock(&block.run_id, || -> Result<()> {
                    let tx = self
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    step_progress::append_record_note_in_tx(
                        &tx,
                        &block.run_id,
                        &canonical_step,
                        &note,
                        private_values,
                        now,
                    )?;
                    if !split_fault {
                        save_driver_state_in_tx(&tx, &next_st, now)?;
                    }
                    tx.commit()?;
                    Ok(())
                })?;
                if split_fault {
                    return Err(WorkflowError::invalid(
                        "simulated crash between record note write and driver state write",
                    ));
                }
                *st = next_st;
                match target {
                    TransitionTarget::NextStage(next_id) => Ok(DriverOutcome::Stepped {
                        next_stage_id: next_id,
                    }),
                    TransitionTarget::EndBlock(res) => {
                        self.finish_block_with_result(block, st, &res, private_values, now)
                    }
                }
            }
            other => Ok(DriverOutcome::UnsupportedStepKind {
                kind: other.to_owned(),
            }),
        }
    }

    /// Drives `block` step by step until a block report is ready, a gate blocks, a points card is
    /// needed, or `max_steps` is reached.
    #[allow(clippy::too_many_arguments)]
    pub fn drive_block_to_report<P: DriverPort>(
        &mut self,
        block: &ServerBlock,
        port: &mut P,
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        max_steps: usize,
        now: &str,
    ) -> Result<DriverOutcome> {
        let mut st = match self.init_or_resume_block(block, now)? {
            Ok(s) => s,
            Err(rejected) => return Ok(rejected),
        };
        for _ in 0..max_steps {
            match self.step_once(
                block,
                &mut st,
                port,
                private_values,
                server_caps,
                where_checked_this_session,
                old_ai_confirmed_gone,
                now,
            )? {
                DriverOutcome::Stepped { .. } | DriverOutcome::StepRetryScheduled { .. } => {
                    continue
                }
                terminal => return Ok(terminal),
            }
        }
        Ok(DriverOutcome::CircleLimitReached)
    }

    /// Computes an aggregate `(version_sum, digest)` covering EVERY step in `reads_steps` so a
    /// change to ANY read step invalidates a pending `yes`, optionally collecting markdown
    /// headings from each saved step text.
    fn compute_reads_snapshot(
        conn: &Connection,
        run_id: &str,
        reads_steps: &[String],
        mut headings_out: Option<&mut Vec<(String, String)>>,
    ) -> Result<(u32, String)> {
        let mut version_sum = 0u32;
        let mut digest_input = String::new();
        for rstep in reads_steps {
            if let Some(saved) = super::safety::latest_version(conn, run_id, rstep)? {
                version_sum = version_sum.saturating_add(saved.version);
                digest_input.push_str("step:");
                digest_input.push_str(rstep);
                digest_input.push(':');
                digest_input.push_str(&saved.version.to_string());
                digest_input.push(':');
                digest_input.push_str(&saved.sha256);
                digest_input.push('\n');
                if let Some(ref mut out) = headings_out {
                    out.extend(Self::extract_markdown_headings(&saved.text));
                }
            } else {
                // Item 0 (CONTRACT line 171): a step in `reads` that made nothing yet is
                // recorded in the digest as `not_made` so a later first version changes it.
                digest_input.push_str("step:");
                digest_input.push_str(rstep);
                digest_input.push_str(":not_made\n");
            }
        }
        let digest = if digest_input.is_empty() {
            String::new()
        } else {
            super::safety::sha256_hex(digest_input.as_bytes())
        };
        Ok((version_sum, digest))
    }

    /// Extracts markdown `#` / `##` / `###` heading sections from saved step text so `sections`
    /// lookups find real section bodies before cleaning. Ignores `#` lines inside fenced code
    /// blocks (```` ``` ```` or `~~~`), respecting opening fence length so 3 backticks never close
    /// a 4-backtick fence.
    pub fn extract_markdown_headings(text: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut current_heading: Option<String> = None;
        let mut current_body = String::new();
        let mut active_fence: Option<(char, usize)> = None;
        for line in text.lines() {
            let trimmed = line.trim_start();
            if let Some((fence_ch, open_len)) = active_fence {
                let run_len = trimmed.chars().take_while(|&c| c == fence_ch).count();
                let rest = trimmed[run_len..].trim();
                if run_len >= open_len && rest.is_empty() {
                    active_fence = None;
                }
                if current_heading.is_some() {
                    if !current_body.is_empty() {
                        current_body.push('\n');
                    }
                    current_body.push_str(line);
                }
                continue;
            }
            let backticks = trimmed.chars().take_while(|&c| c == '`').count();
            if backticks >= 3 {
                active_fence = Some(('`', backticks));
                if current_heading.is_some() {
                    if !current_body.is_empty() {
                        current_body.push('\n');
                    }
                    current_body.push_str(line);
                }
                continue;
            }
            let tildes = trimmed.chars().take_while(|&c| c == '~').count();
            if tildes >= 3 {
                active_fence = Some(('~', tildes));
                if current_heading.is_some() {
                    if !current_body.is_empty() {
                        current_body.push('\n');
                    }
                    current_body.push_str(line);
                }
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('#') {
                let heading_text = rest.trim_start_matches('#').trim();
                if !heading_text.is_empty() {
                    if let Some(prev_h) = current_heading.take() {
                        out.push((prev_h, current_body.trim().to_owned()));
                        current_body.clear();
                    }
                    current_heading = Some(heading_text.to_owned());
                    continue;
                }
            }
            if current_heading.is_some() {
                if !current_body.is_empty() {
                    current_body.push('\n');
                }
                current_body.push_str(line);
            }
        }
        if let Some(prev_h) = current_heading {
            out.push((prev_h, current_body.trim().to_owned()));
        }
        out
    }

    /// Persists `report_in_flight = true` ("the report may be out") BEFORE calling `send_fn`,
    /// then invokes `send_fn(&report_json)` and updates durable state based on the transport
    /// outcome.
    ///
    /// When `self.faults.send_report_before_persisting_in_flight` is set (planted-fault test),
    /// calls `send_fn` BEFORE persisting `report_in_flight` so the outside observer catches
    /// `ObserverViolation::ReportSentBeforePersistingInFlight`.
    pub fn send_saved_report<F>(
        &mut self,
        run_id: &str,
        block_id: &str,
        now: &str,
        send_fn: F,
    ) -> Result<ReportSendOutcome>
    where
        F: FnOnce(&str) -> ReportTransportReply,
    {
        if self.fault_send_report_before_persisting_in_flight() {
            let st = super::one_move::load_state(self.conn, run_id)?;
            let Some(payload) = st.pending_report else {
                return Ok(ReportSendOutcome::NothingToSend);
            };
            self.observed.push(ObservedEvent::ReportTransmitted {
                run_id: run_id.to_owned(),
                endpoint: "/v1/runs/report".to_owned(),
                body: payload.clone(),
            });
            let reply = send_fn(&payload);
            let _ = super::one_move::mark_report_in_flight(self.conn, run_id, block_id, now)?;
            self.observed.push(ObservedEvent::ReportMarkedInFlight {
                run_id: run_id.to_owned(),
                block_id: block_id.to_owned(),
            });
            return self.apply_report_transport_reply(run_id, reply, now);
        }

        let Some(payload) =
            super::one_move::mark_report_in_flight(self.conn, run_id, block_id, now)?
        else {
            return Ok(ReportSendOutcome::NothingToSend);
        };
        self.observed.push(ObservedEvent::ReportMarkedInFlight {
            run_id: run_id.to_owned(),
            block_id: block_id.to_owned(),
        });
        self.observed.push(ObservedEvent::ReportTransmitted {
            run_id: run_id.to_owned(),
            endpoint: "/v1/runs/report".to_owned(),
            body: payload.clone(),
        });
        let reply = send_fn(&payload);
        self.apply_report_transport_reply(run_id, reply, now)
    }

    fn apply_report_transport_reply(
        &mut self,
        run_id: &str,
        reply: ReportTransportReply,
        now: &str,
    ) -> Result<ReportSendOutcome> {
        match reply {
            ReportTransportReply::Accepted => {
                super::one_move::clear_accepted_report(self.conn, run_id, now)?;
                Ok(ReportSendOutcome::Accepted)
            }
            ReportTransportReply::ClearlyRefused => {
                super::one_move::on_report_clearly_refused(self.conn, run_id, now)?;
                Ok(ReportSendOutcome::ClearlyRefused)
            }
            ReportTransportReply::NoAnswerOrRetry => {
                // Keep `pending_report` and `report_in_flight = true` intact on disk AND record
                // that at least one send attempt had no clear answer (S3).
                super::one_move::mark_report_uncertain_send(self.conn, run_id, now)?;
                Ok(ReportSendOutcome::LeftInFlight)
            }
        }
    }
}

/// Transport reply passed back to [`BlockDriver::send_saved_report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportTransportReply {
    Accepted,
    ClearlyRefused,
    NoAnswerOrRetry,
}

/// Outcome of [`BlockDriver::send_saved_report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportSendOutcome {
    NothingToSend,
    Accepted,
    ClearlyRefused,
    LeftInFlight,
}

#[derive(Debug, Default, Clone, Copy)]
struct RouteAnalysis {
    reaches_non_stopped_end: bool,
    reaches_stopped_end: bool,
    reworks_same_work: bool,
    hits_later_ask_same_work: bool,
    leads_back_to_self: bool,
    goes_on_to_other_work: bool,
    unknown: bool,
}

enum RouteTarget {
    Goto(String),
    EndFrame(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionTarget {
    NextStage(String),
    EndBlock(String),
}

/// Helper for tests: constructs a default person `CardAnswer` choosing `option_id`.
pub fn person_choice_answer(question_id: &str, option_id: &str, is_yes: bool) -> CardAnswer {
    CardAnswer {
        question_id: question_id.to_owned(),
        choice: option_id.to_owned(),
        is_yes,
        tick_checked: false,
        words: None,
        answered_by: Answerer::Person,
        opens_new_point: false,
    }
}

/// Helper for tests: settles any open points returned by `NeedsPointsCard` so a block can report.
pub fn settle_open_points_for_test(
    conn: &mut Connection,
    run_id: &str,
    point_ids: &[String],
) -> Result<()> {
    open_points::settle_points(conn, run_id, point_ids, true)
}
