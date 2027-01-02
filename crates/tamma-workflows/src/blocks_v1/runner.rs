//! `blocks.v1` piece-1 block runner with a single mandatory pre-step gate.
//!
//! Every step of every kind (`task`, `check`, `ask`, `look`, `record`) enters through ONE place
//! ([`BlockRunner::pre_step_gate`]):
//! 1. Priority order (`stop` > `late_no_hold` > unresolved `pending_report` / `report_in_flight` >
//!    restart `where` / unfinished old AI / server capabilities).
//! 2. Piece-2 private-places check hook ([`check_private_places_hook`], reserved so piece 2 drops
//!    into the single gate without adding any second path).
//! 3. Guarantee rules (`pre_start`, `refusals`, `safety` scrubbing, `taken_back`, `who_checks`,
//!    `orchestrator_boundary`, `approvals`, `open_points`, `step_progress`).
//! 4. Step execution and durable atomic persistence before emitting any card or server report.

use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::Value;

use crate::error::{Result, WorkflowError};

use super::approvals::{self, AnswerOutcome, CardAnswer, LiveWorkSnapshot, ShownCard};
use super::observer::{ObservedCardKind, ObservedEvent};
use super::one_move::{self, global_run_locks};
use super::open_points;
use super::pre_start::{self, PreStartDecision, PreStartInput};
use super::restart_recovery::{self, RestartDecision, ServerCapabilitiesState};
use super::safety::{self, SavedTextVersion};
use super::step_progress::{
    self, AssembledBrief, ExtraBriefInputs, StepBriefInputs, TryAttemptOutcome,
};
use super::taken_back::{self, TakenBackOutcome};
use super::validator;
use super::SUPPORTED_BLOCKS_V1_PIECE;

/// Piece-2 hook called inside the single pre-step gate before every step of every kind.
/// In piece 1 this is a no-op returning `Ok(())`; piece 2 wires the private-places check here.
pub fn check_private_places_hook(_run_id: &str, _step_id: &str) -> Result<()> {
    Ok(())
}

/// Optional test-only fault switches for planted-fault verification against the outside observer.
/// Compiled ONLY in test builds (`cfg(any(test, feature = "test-fixtures"))`, V7).
#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunnerFaults {
    pub skip_pre_ai_refusal_check: bool,
    pub skip_pre_ai_scrub: bool,
    pub skip_card_before_answer: bool,
    pub omit_open_points_from_card: bool,
    pub leak_private_text_on_wire: bool,
    pub send_report_before_persisting_in_flight: bool,
    /// Planted fault: commits step result/answer/note BEFORE saving driver state (and aborts
    /// before the second write) so crash-recovery tests catch non-atomic step transitions.
    pub split_driver_state_write: bool,
    /// Planted fault (T4): skips the `where_checked_this_session` check in `pre_step_gate`.
    pub skip_where_check_after_restart: bool,
    /// Planted fault (T4): skips stripping `yes` buttons when work is unshowable.
    pub skip_unshowable_yes_strip: bool,
    /// Planted fault (T4): skips the partial-result auto-retry cap and marks partial work done.
    pub skip_partial_retry_cap: bool,
    /// Planted fault (T4): ignores open points when finishing a block as done.
    pub skip_open_point_block: bool,
    /// Planted fault (T4): ignores `late_no_hold` in `pre_step_gate`.
    pub skip_late_no_hold: bool,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl RunnerFaults {
    pub const fn none() -> Self {
        Self {
            skip_pre_ai_refusal_check: false,
            skip_pre_ai_scrub: false,
            skip_card_before_answer: false,
            omit_open_points_from_card: false,
            leak_private_text_on_wire: false,
            send_report_before_persisting_in_flight: false,
            split_driver_state_write: false,
            skip_where_check_after_restart: false,
            skip_unshowable_yes_strip: false,
            skip_partial_retry_cap: false,
            skip_open_point_block: false,
            skip_late_no_hold: false,
        }
    }
}

/// Metadata required to build a valid `RunsReportRequest` wire payload.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockReportMeta<'a> {
    pub computer: &'a str,
    pub flow: &'a str,
    pub version: &'a str,
    pub block_id: &'a str,
    pub number: u64,
    pub result: &'a str,
    pub state: Value,
    pub ends_as_done: bool,
}

/// Outcome of a mock or real AI step attempt handed back to the runner.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AiStepReply {
    /// Step finished cleanly with text/document.
    Done { text: String, has_document: bool },
    /// Step produced only a part (`a_part`): marked `is_only_a_part = true` directly on the saved
    /// result so no later card button strips the mark until a new whole result is saved.
    OnlyAPart { text: String },
    /// Step replied `blocked` with explanation text (never saved as a result).
    Blocked { explanation: String },
    /// Step failed (optionally attaching a partial/failed document that does NOT satisfy a
    /// missing `done_when: document`).
    Failed { maybe_text: Option<String> },
    /// AI returned an unusable answer (e.g. missing or unknown option word): keeps any produced
    /// text, records the cleaned failure reason, and counts as a try that gave nothing usable.
    Unusable {
        maybe_text: Option<String>,
        reason: String,
    },
    /// Transient provider/network/quota/sign-out condition: waits without burning a failed try
    /// (W11).
    Waiting { reason: String },
    /// Non-transient provider condition that will not end by itself (e.g. `context_too_small`,
    /// `disk_full`, or empty `waiting_on`): opens a card without burning a try (BB2).
    NeedsCard { reason: String },
}

/// Outcome of a single runner tick through the unified pre-step gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerStepOutcome {
    /// Stopped by priority gate (stop button, late-no, unresolved report, restart `where`, old AI
    /// card, or server capability rollback).
    BlockedByGate(RestartDecision),
    /// Pre-start check refused launching the AI and produced a card (or handover).
    PreStartBlocked(PreStartDecision),
    /// Transient provider/network/quota/sign-out condition: wait without counting a failed try (W11).
    WaitingForProvider { reason: String },
    /// Non-transient provider condition that will not end by itself: open a card without burning a try (BB2).
    StepNeedsCard { reason: String },
    /// Step brief exceeded AI context window without silent truncation.
    BriefTooLong {
        total_bytes: usize,
        max_bytes: usize,
    },
    /// AI finished after a withdrawal was already saved: result ignored, saved work kept.
    ResultIgnoredAfterWithdrawal {
        saved_artifacts_summary: Option<String>,
    },
    /// Step completed and saved a cleaned result version.
    StepSaved {
        saved: SavedTextVersion,
        next_route_key: String,
    },
    /// Step produced only a part (`a_part`, CONTRACT lines 180–182): saved `is_only_a_part = true`
    /// and `part:<step>` open point, stayed at the same step (never advances on its own), and
    /// retries once by itself before showing the failed-step card with `"Take the part"`.
    StepPartialRetryOrCard {
        saved: SavedTextVersion,
        try_count: u32,
        cap_reached: bool,
    },
    /// Step produced a `blocked` reply (shown on next card, handed to next try, never a result).
    StepBlocked { cleaned_explanation: String },
    /// Step failed or lacked required `done_when: document`; try counter updated (`077-failure-back`
    /// rule enforced).
    StepRetryOrFailedCard { try_count: u32, cap_reached: bool },
    /// Ask step evaluated through `approvals::validate_and_record_answer`.
    AskEvaluated(AnswerOutcome),
    /// Block report saved durably in `pending_report` and ready to send.
    ReadyToReport {
        report_json: String,
        result: String,
        partial_steps: Vec<String>,
        missing_steps: Vec<String>,
    },
    /// Block tried to finish as done while open points remain -> points card must be shown.
    NeedsPointsCard {
        open_point_ids: Vec<String>,
        partial_steps: Vec<String>,
    },
    /// Flow/block rejected by validator (e.g. piece not supported yet).
    ValidationRejected { code: &'static str, message: String },
}

/// Result of Phase 1 of an AI step ([`BlockRunner::prepare_ai_task_step`]): either ready to
/// invoke the AI with the cleaned brief (with no SQLite lock held), or stopped early by a gate,
/// pre-start card, or brief-too-long check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedAiRunnerStep {
    Ready { scrubbed_brief: String },
    Early(RunnerStepOutcome),
}

/// Stateful piece-1 block runner bound to a SQLite connection and an external observer sink.
#[derive(Debug)]
pub struct BlockRunner<'a> {
    conn: &'a mut Connection,
    supported_piece: u32,
    #[cfg(any(test, feature = "test-fixtures"))]
    faults: RunnerFaults,
    observed: Vec<ObservedEvent>,
}

impl<'a> BlockRunner<'a> {
    /// Creates a production runner using `SUPPORTED_BLOCKS_V1_PIECE` and no injected faults.
    pub fn new(conn: &'a mut Connection) -> Self {
        Self::with_piece(conn, SUPPORTED_BLOCKS_V1_PIECE)
    }

    /// Creates a production runner with an explicit `supported_piece` and no fault switches (V7).
    pub fn with_piece(conn: &'a mut Connection, supported_piece: u32) -> Self {
        Self {
            conn,
            supported_piece,
            #[cfg(any(test, feature = "test-fixtures"))]
            faults: RunnerFaults::none(),
            observed: Vec::new(),
        }
    }

    /// Creates a runner with an explicit supported piece (for piece-1 playback tests while
    /// `SUPPORTED_BLOCKS_V1_PIECE` stays `0`) and optional planted faults (test-only, V7).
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
        }
    }

    #[inline]
    fn fault_skip_pre_ai_refusal_check(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_pre_ai_refusal_check
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_skip_pre_ai_scrub(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_pre_ai_scrub
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_skip_card_before_answer(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_card_before_answer
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_omit_open_points_from_card(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.omit_open_points_from_card
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_leak_private_text_on_wire(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.leak_private_text_on_wire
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

    #[inline]
    fn fault_skip_partial_retry_cap(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_partial_retry_cap
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
        }
    }

    #[inline]
    fn fault_skip_open_point_block(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            self.faults.skip_open_point_block
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            false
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

    /// Returns the externally recorded transcript events for auditing with
    /// [`super::observer::audit_transcript`].
    pub fn observed_events(&self) -> &[ObservedEvent] {
        &self.observed
    }

    /// Validates a flow JSON against this runner's `supported_piece` before anything starts.
    /// Returns `None` when valid, or `Some(RunnerStepOutcome::ValidationRejected { .. })` when
    /// refused.
    pub fn validate_flow(&self, flow_json: &Value) -> Option<RunnerStepOutcome> {
        match validator::validate_flow_for_piece(flow_json, self.supported_piece) {
            Ok(()) => None,
            Err(err) => Some(RunnerStepOutcome::ValidationRejected {
                code: err.code,
                message: err.message,
            }),
        }
    }

    /// THE SINGLE PRE-STEP GATE: every step of every kind (`task`, `check`, `ask`, `look`,
    /// `record`, and sub-`part`) MUST pass through here first.
    ///
    /// Priority order (delegating to `one_move::next_outbound_action`):
    /// 1. Persisted Stop button (`stopped_by_person`) -> `SendEnd`.
    /// 2. Persisted late-no "Stop it" (`late_no_stop_pressed`) -> `SendStoppedReport`.
    /// 3. Persisted late-no hold (`late_no_hold`) -> `WaitForLateNoCard`.
    /// 4. Unresolved saved or in-flight report (`pending_report` / `report_in_flight`) ->
    ///    `SendKeptReport` (new work NEVER begins while a report is unresolved).
    /// 5. Restart recovery (`decide_after_restart`: server capabilities, unfinished AI, `where`).
    /// 6. Piece-2 private-places hook (`check_private_places_hook`).
    pub fn check_pre_step_gate(
        &mut self,
        run_id: &str,
        step_id: &str,
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
    ) -> Result<Option<RunnerStepOutcome>> {
        self.pre_step_gate(
            run_id,
            step_id,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
        )
    }

    fn pre_step_gate(
        &mut self,
        run_id: &str,
        step_id: &str,
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
    ) -> Result<Option<RunnerStepOutcome>> {
        let move_state = one_move::load_state(self.conn, run_id)?;
        match one_move::next_outbound_action(&move_state) {
            one_move::OutboundAction::SendEnd => {
                return Ok(Some(RunnerStepOutcome::BlockedByGate(
                    RestartDecision::SendEnd,
                )));
            }
            one_move::OutboundAction::SendStoppedReport => {
                return Ok(Some(RunnerStepOutcome::BlockedByGate(
                    RestartDecision::SendStoppedReport,
                )));
            }
            one_move::OutboundAction::HoldForLateNoCard => {
                if !self.fault_skip_late_no_hold() {
                    return Ok(Some(RunnerStepOutcome::BlockedByGate(
                        RestartDecision::WaitForLateNoCard,
                    )));
                }
            }
            one_move::OutboundAction::SendSavedReport(report_json) => {
                self.observed.push(ObservedEvent::RestartObserved {
                    saved_report_may_be_out: true,
                    where_asked_before_work: where_checked_this_session,
                    new_work_started: false,
                });
                return Ok(Some(RunnerStepOutcome::BlockedByGate(
                    RestartDecision::SendKeptReport { report_json },
                )));
            }
            one_move::OutboundAction::None => {}
        }
        if move_state.report_in_flight {
            self.observed.push(ObservedEvent::RestartObserved {
                saved_report_may_be_out: true,
                where_asked_before_work: where_checked_this_session,
                new_work_started: false,
            });
            return Ok(Some(RunnerStepOutcome::BlockedByGate(
                RestartDecision::SendKeptReport {
                    report_json: String::new(),
                },
            )));
        }

        let effective_where_checked =
            where_checked_this_session || self.fault_skip_where_check_after_restart();
        let decision = restart_recovery::decide_after_restart(
            self.conn,
            run_id,
            server_caps,
            effective_where_checked,
            old_ai_confirmed_gone,
        )?;
        if decision != RestartDecision::ContinueRun
            && !(self.fault_skip_late_no_hold() && decision == RestartDecision::WaitForLateNoCard)
        {
            if decision == RestartDecision::AskWhereFirst {
                self.observed.push(ObservedEvent::RestartObserved {
                    saved_report_may_be_out: false,
                    where_asked_before_work: false,
                    new_work_started: false,
                });
            }
            return Ok(Some(RunnerStepOutcome::BlockedByGate(decision)));
        }

        check_private_places_hook(run_id, step_id)?;
        Ok(None)
    }

    /// Executes one AI `task` step through the single pre-step gate, pre-start check, final
    /// fail-closed scrub, withdrawal race check (`taken_back::try_accept_ai_result`), durable
    /// `077-failure-back` accounting, and atomic result + open-point persistence.
    #[allow(clippy::too_many_arguments)]
    pub fn run_ai_task_step<F>(
        &mut self,
        run_id: &str,
        start_id: &str,
        pre_start_input: &PreStartInput,
        reads_steps: &[&str],
        done_when_document: bool,
        max_tries: u32,
        person_words: &[String],
        project_areas_summary: Option<&str>,
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
        invoke_ai: F,
    ) -> Result<RunnerStepOutcome>
    where
        F: FnOnce(&str) -> AiStepReply,
    {
        self.run_ai_task_step_with_tx_hook(
            run_id,
            start_id,
            pre_start_input,
            &ExtraBriefInputs::default(),
            reads_steps,
            done_when_document,
            max_tries,
            person_words,
            project_areas_summary,
            private_values,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
            now,
            invoke_ai,
            |_, _| Ok(()),
        )
    }

    /// Phase 1 of an AI `task`/`check` step (U2): runs the pre-step gate, loads `reads_steps`,
    /// assembles the brief, runs `pre_start::check_and_record_ai_start_with_faults` (durably
    /// writing `blocks_v1_ai_starts` + `BegunState::AiStartWritten` BEFORE anything is sent to the
    /// AI), and runs the fail-closed outbound scrub.
    ///
    /// Callers can release the SQLite connection lock after this returns `Ready { scrubbed_brief }`,
    /// invoke the AI on its own thread, and then commit the reply via [`Self::commit_ai_task_reply`].
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_ai_task_step(
        &mut self,
        run_id: &str,
        start_id: &str,
        pre_start_input: &PreStartInput,
        extra_brief: &ExtraBriefInputs<'_>,
        reads_steps: &[&str],
        person_words: &[String],
        project_areas_summary: Option<&str>,
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<PreparedAiRunnerStep> {
        if let Some(blocked) = self.pre_step_gate(
            run_id,
            &pre_start_input.step_id,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
        )? {
            return Ok(PreparedAiRunnerStep::Early(blocked));
        }

        // Load saved texts for `reads_steps`, explicitly tagging any result whose saved row has
        // `is_only_a_part == true` so downstream readers always see the mark regardless of card
        // buttons like "Go on without it" or "Work on it again".
        let mut step_texts: Vec<(String, String)> = Vec::new();
        for &rstep in reads_steps {
            if let Some(saved) = safety::latest_version(self.conn, run_id, rstep)? {
                let text = if saved.is_only_a_part {
                    format!("[only a part]\n{}", saved.text)
                } else {
                    saved.text
                };
                step_texts.push((rstep.to_owned(), text));
            }
        }

        let brief = step_progress::assemble_full_step_brief(
            self.conn,
            &StepBriefInputs {
                run_id,
                step_id: &pre_start_input.step_id,
                reads_steps,
                step_texts: &step_texts,
                person_words,
                project_areas_summary,
                program_output: None,
                max_program_output_bytes: 16_384,
                max_total_brief_bytes: 128_000,
                private_values,
            },
            extra_brief,
        )?;
        let brief_text = match brief {
            AssembledBrief::Ready { text } => text,
            AssembledBrief::TooLongForAi {
                total_bytes,
                max_bytes,
            } => {
                return Ok(PreparedAiRunnerStep::Early(
                    RunnerStepOutcome::BriefTooLong {
                        total_bytes,
                        max_bytes,
                    },
                ));
            }
        };

        // Single-use pre-AI refusal lookup & fail-closed final scrub recorded for the observer.
        if !self.fault_skip_pre_ai_refusal_check() {
            #[cfg(any(test, feature = "test-fixtures"))]
            let pre_outcome = pre_start::check_and_record_ai_start_with_faults(
                self.conn,
                pre_start_input,
                start_id,
                now,
                self.faults.skip_late_no_hold,
            )?;
            #[cfg(not(any(test, feature = "test-fixtures")))]
            let pre_outcome =
                pre_start::check_and_record_ai_start(self.conn, pre_start_input, start_id, now)?;
            self.observed.push(ObservedEvent::PreAiRefusalChecked {
                start_id: start_id.to_owned(),
            });
            if !matches!(pre_outcome, PreStartDecision::StartRecorded { .. }) {
                return Ok(PreparedAiRunnerStep::Early(
                    RunnerStepOutcome::PreStartBlocked(pre_outcome),
                ));
            }
        }
        let scrubbed_brief = if !self.fault_skip_pre_ai_scrub() {
            let cleaned = safety::scan_and_clean(&brief_text, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?;
            self.observed.push(ObservedEvent::PreAiScrubbed {
                start_id: start_id.to_owned(),
            });
            cleaned.text
        } else {
            brief_text
        };
        self.observed.push(ObservedEvent::AiStarted {
            start_id: start_id.to_owned(),
            is_orchestrator: pre_start_input.is_orchestrator,
        });
        Ok(PreparedAiRunnerStep::Ready { scrubbed_brief })
    }

    /// Phase 3 of an AI `task`/`check` step (U2): marks the AI start finished, checks for
    /// withdrawals/stops recorded while the AI ran, and atomically commits the cleaned result,
    /// try accounting, open points, and `after_save_in_tx` hook in ONE `IMMEDIATE` transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_ai_task_reply<H>(
        &mut self,
        run_id: &str,
        start_id: &str,
        step_id: &str,
        reads_steps: &[&str],
        done_when_document: bool,
        max_tries: u32,
        private_values: &[String],
        now: &str,
        reply: AiStepReply,
        after_save_in_tx: H,
    ) -> Result<RunnerStepOutcome>
    where
        H: FnOnce(&Connection, &str) -> Result<()>,
    {
        // Race check against withdrawals recorded while the AI was running (`taken-back`).
        // CC6: do NOT mark the AI start finished before the result/try/card transaction commits;
        // only mark it finished inside the saving transaction (or here once withdrawal is confirmed).
        if !self.fault_skip_pre_ai_refusal_check() {
            if let TakenBackOutcome::LateResultIgnored {
                saved_artifacts_summary,
            } = taken_back::try_accept_ai_result(self.conn, run_id, start_id, now)?
            {
                let _ = pre_start::mark_ai_start_finished(self.conn, start_id, now);
                return Ok(RunnerStepOutcome::ResultIgnoredAfterWithdrawal {
                    saved_artifacts_summary,
                });
            }
        }

        match reply {
            AiStepReply::Done { text, has_document } => {
                if done_when_document && !has_document {
                    // `077-failure-back`: atomically persist missing-document flag, try count, and
                    // driver state transition in ONE immediate transaction.
                    let attempt =
                        global_run_locks().with_lock(run_id, || -> Result<TryAttemptOutcome> {
                            let tx = self
                                .conn
                                .transaction_with_behavior(TransactionBehavior::Immediate)?;
                            let attempt = step_progress::record_step_try_in_tx(
                                &tx,
                                run_id,
                                step_id,
                                None,
                                Some(true),
                                max_tries,
                                now,
                            )?;
                            pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                            tx.commit()?;
                            Ok(attempt)
                        })?;
                    let (try_count, cap_reached) = match attempt {
                        TryAttemptOutcome::NoProgress {
                            try_count,
                            cap_reached,
                        } => (try_count, cap_reached),
                        TryAttemptOutcome::ProgressRecorded { try_count } => (try_count, false),
                    };
                    return Ok(RunnerStepOutcome::StepRetryOrFailedCard {
                        try_count,
                        cap_reached,
                    });
                }

                // Atomically save whole result, settle any earlier `part:{step_id}` open point,
                // update step try progress + `awaiting_missing_document = false`, AND run the
                // driver state hook in ONE immediate transaction.
                let saved =
                    global_run_locks().with_lock(run_id, || -> Result<SavedTextVersion> {
                        let tx = self
                            .conn
                            .transaction_with_behavior(TransactionBehavior::Immediate)?;
                        let saved = safety::save_cleaned_version_with_part_flag(
                            &tx,
                            run_id,
                            step_id,
                            &text,
                            false,
                            private_values,
                            now,
                        )?;
                        tx.execute(
                            "UPDATE blocks_v1_open_points
                         SET settled_for_good = 1, settled_for_version = subject_version
                         WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
                            params![run_id, format!("part:{step_id}")],
                        )?;
                        tx.execute(
                            "DELETE FROM blocks_v1_step_tries
                             WHERE run_id = ?1 AND step_id = ?2",
                            params![run_id, format!("__partial__:{step_id}")],
                        )?;
                        let _ = step_progress::record_step_try_in_tx(
                            &tx,
                            run_id,
                            step_id,
                            Some(&saved.sha256),
                            Some(false),
                            max_tries,
                            now,
                        )?;
                        after_save_in_tx(&tx, "done")?;
                        pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                        tx.commit()?;
                        Ok(saved)
                    })?;

                Ok(RunnerStepOutcome::StepSaved {
                    saved,
                    next_route_key: "done".to_owned(),
                })
            }
            AiStepReply::OnlyAPart { text } => {
                // R4 (CONTRACT lines 180–182): atomically save partial result
                // (`is_only_a_part = true`), its blocking `Part` open point, partial-try count
                // (1 auto-retry for what is missing, then failed-step card with "Take the part"),
                // AND `after_save_in_tx` hook (which records `last_partial_option` while staying
                // at the same step).
                let (saved, attempt) = global_run_locks().with_lock(
                    run_id,
                    || -> Result<(SavedTextVersion, TryAttemptOutcome)> {
                        let tx = self
                            .conn
                            .transaction_with_behavior(TransactionBehavior::Immediate)?;
                        let saved = safety::save_cleaned_version_with_part_flag(
                            &tx,
                            run_id,
                            step_id,
                            &text,
                            true,
                            private_values,
                            now,
                        )?;
                        tx.execute(
                            "INSERT OR REPLACE INTO blocks_v1_open_points (
                            run_id, point_id, kind, reason, subject_key, subject_version,
                            settled_for_version, settled_for_good, showable, created_at
                        ) VALUES (?1, ?2, 'part', ?3, ?4, ?5, NULL, 0, 1, ?6)",
                            params![
                                run_id,
                                format!("part:{step_id}"),
                                format!("step `{step_id}` made only a part"),
                                step_id,
                                i64::from(saved.version),
                                now,
                            ],
                        )?;
                        let partial_try_key = format!("__partial__:{step_id}");
                        // T6: hash ONLY upstream input work (excluding this step's own prior
                        // output and its `part:<step>` open point) so automatic partial retries
                        // of the same input hit the retry cap, while a new upstream version or
                        // a new person wish/direction resets the partial count.
                        let mut upstream_fp_input = String::new();
                        for rstep in reads_steps {
                            if *rstep == step_id {
                                continue;
                            }
                            if let Some(sv) = safety::latest_version(&tx, run_id, rstep)? {
                                upstream_fp_input.push_str(rstep);
                                upstream_fp_input.push(':');
                                upstream_fp_input.push_str(&sv.version.to_string());
                                upstream_fp_input.push(':');
                                upstream_fp_input.push_str(&sv.sha256);
                                upstream_fp_input.push('\n');
                            }
                        }
                        if let Ok(mut stmt) = tx.prepare(
                            "SELECT wish_id FROM blocks_v1_wishes
                             WHERE run_id = ?1 AND task_settled = 0
                             ORDER BY wish_id ASC",
                        ) {
                            let rows =
                                stmt.query_map(params![run_id], |r| r.get::<_, String>(0))?;
                            for w in rows {
                                upstream_fp_input.push_str("wish:");
                                upstream_fp_input.push_str(&w?);
                                upstream_fp_input.push('\n');
                            }
                        }
                        // Include ALL pending word IDs (including already-delivered ones) so
                        // marking words delivered on try 1 never mutates the fingerprint on
                        // the automatic retry, while a NEW person direction/answer adds a new
                        // `word_id` and resets the partial counter.
                        if let Ok(mut stmt) = tx.prepare(
                            "SELECT word_id FROM blocks_v1_pending_words
                             WHERE run_id = ?1
                             ORDER BY word_id ASC",
                        ) {
                            let rows =
                                stmt.query_map(params![run_id], |r| r.get::<_, String>(0))?;
                            for w in rows {
                                upstream_fp_input.push_str("words:");
                                upstream_fp_input.push_str(&w?);
                                upstream_fp_input.push('\n');
                            }
                        }
                        let upstream_sha = safety::sha256_hex(upstream_fp_input.as_bytes());
                        let prev_upstream_sha: Option<String> =
                            rusqlite::OptionalExtension::optional(tx.query_row(
                                "SELECT last_failed_reason FROM blocks_v1_step_tries
                                 WHERE run_id = ?1 AND step_id = ?2",
                                params![run_id, partial_try_key],
                                |r| r.get(0),
                            ))?
                            .flatten();
                        if prev_upstream_sha
                            .as_deref()
                            .is_some_and(|prev| prev != upstream_sha)
                        {
                            step_progress::reset_step_tries_in_tx(
                                &tx,
                                run_id,
                                &partial_try_key,
                                now,
                            )?;
                        }
                        let attempt = step_progress::record_step_try_with_reason_in_tx(
                            &tx,
                            run_id,
                            &partial_try_key,
                            None,
                            Some(true),
                            Some(&upstream_sha),
                            2,
                            now,
                        )?;
                        after_save_in_tx(&tx, "a_part")?;
                        pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                        tx.commit()?;
                        Ok((saved, attempt))
                    },
                )?;
                let (try_count, cap_reached) = match attempt {
                    TryAttemptOutcome::NoProgress {
                        try_count,
                        cap_reached,
                    } => (try_count, cap_reached),
                    TryAttemptOutcome::ProgressRecorded { try_count } => (try_count, false),
                };
                if self.fault_skip_partial_retry_cap() {
                    return Ok(RunnerStepOutcome::StepPartialRetryOrCard {
                        saved,
                        try_count: 1,
                        cap_reached: false,
                    });
                }
                Ok(RunnerStepOutcome::StepPartialRetryOrCard {
                    saved,
                    try_count,
                    cap_reached,
                })
            }
            AiStepReply::Blocked { explanation } => {
                let cleaned = global_run_locks().with_lock(run_id, || -> Result<String> {
                    let tx = self
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let cleaned = step_progress::record_blocked_text_in_tx(
                        &tx,
                        run_id,
                        step_id,
                        &explanation,
                        private_values,
                        now,
                    )?;
                    after_save_in_tx(&tx, "blocked")?;
                    pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                    tx.commit()?;
                    Ok(cleaned)
                })?;
                Ok(RunnerStepOutcome::StepBlocked {
                    cleaned_explanation: cleaned,
                })
            }
            AiStepReply::Failed { maybe_text } => {
                // `cases/077-failure-back`: a failed try's error message is NOT saved work
                // progress — pass `None` as `new_digest` so changing error messages never reset
                // `try_count` indefinitely, while keeping the cleaned failure reason for the next
                // try's brief and the failed-step card.
                let attempt =
                    global_run_locks().with_lock(run_id, || -> Result<TryAttemptOutcome> {
                        let tx = self
                            .conn
                            .transaction_with_behavior(TransactionBehavior::Immediate)?;
                        let cleaned_reason = maybe_text
                            .as_deref()
                            .filter(|t| !t.trim().is_empty())
                            .map(|t| {
                                safety::scan_and_clean(t, private_values)
                                    .map(|c| c.text)
                                    .unwrap_or_else(|_| "step failed".to_owned())
                            })
                            .unwrap_or_else(|| "step failed".to_owned());
                        let attempt = step_progress::record_step_try_with_reason_in_tx(
                            &tx,
                            run_id,
                            step_id,
                            None,
                            None,
                            Some(&cleaned_reason),
                            max_tries,
                            now,
                        )?;
                        pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                        tx.commit()?;
                        Ok(attempt)
                    })?;
                let (try_count, cap_reached) = match attempt {
                    TryAttemptOutcome::NoProgress {
                        try_count,
                        cap_reached,
                    } => (try_count, cap_reached),
                    TryAttemptOutcome::ProgressRecorded { try_count } => (try_count, false),
                };
                Ok(RunnerStepOutcome::StepRetryOrFailedCard {
                    try_count,
                    cap_reached,
                })
            }
            AiStepReply::Unusable { maybe_text, reason } => {
                let cleaned_reason = safety::scan_and_clean(&reason, private_values)
                    .map(|c| c.text)
                    .unwrap_or_else(|_| "unusable AI reply".to_owned());
                let attempt =
                    global_run_locks().with_lock(run_id, || -> Result<TryAttemptOutcome> {
                        let tx = self
                            .conn
                            .transaction_with_behavior(TransactionBehavior::Immediate)?;
                        if let Some(raw_text) =
                            maybe_text.as_deref().filter(|t| !t.trim().is_empty())
                        {
                            let _ = safety::save_cleaned_version_with_part_flag(
                                &tx,
                                run_id,
                                step_id,
                                raw_text,
                                true,
                                private_values,
                                now,
                            )?;
                        }
                        let attempt = step_progress::record_step_try_with_reason_in_tx(
                            &tx,
                            run_id,
                            step_id,
                            None,
                            None,
                            Some(&cleaned_reason),
                            max_tries,
                            now,
                        )?;
                        pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                        tx.commit()?;
                        Ok(attempt)
                    })?;
                let (try_count, cap_reached) = match attempt {
                    TryAttemptOutcome::NoProgress {
                        try_count,
                        cap_reached,
                    } => (try_count, cap_reached),
                    TryAttemptOutcome::ProgressRecorded { try_count } => (try_count, false),
                };
                Ok(RunnerStepOutcome::StepRetryOrFailedCard {
                    try_count,
                    cap_reached,
                })
            }
            AiStepReply::Waiting { reason } => {
                // W11: transient provider/network/quota/sign-out conditions never burn a try, but
                // this AI invocation itself has returned so mark its start row finished atomically.
                let cleaned = safety::scan_and_clean(&reason, private_values)
                    .map(|c| c.text)
                    .unwrap_or_else(|_| "AI provider is temporarily unavailable".to_owned());
                global_run_locks().with_lock(run_id, || -> Result<()> {
                    let tx = self
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                    tx.commit()?;
                    Ok(())
                })?;
                Ok(RunnerStepOutcome::WaitingForProvider { reason: cleaned })
            }
            AiStepReply::NeedsCard { reason } => {
                // BB2: non-transient provider condition (e.g. context_too_small, disk_full, empty
                // waiting_on) that will not end by itself opens a card without burning a try.
                let cleaned = safety::scan_and_clean(&reason, private_values)
                    .map(|c| c.text)
                    .unwrap_or_else(|_| "This AI cannot run this step".to_owned());
                global_run_locks().with_lock(run_id, || -> Result<()> {
                    let tx = self
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    pre_start::mark_ai_start_finished(&tx, start_id, now)?;
                    tx.commit()?;
                    Ok(())
                })?;
                Ok(RunnerStepOutcome::StepNeedsCard { reason: cleaned })
            }
        }
    }

    /// Same as [`Self::run_ai_task_step`], but includes full CONTRACT "What a step gets" metadata
    /// (`extra_brief`) in ONE assembled+cleaned brief and runs
    /// `after_save_in_tx(&tx, next_route_key)` inside the SAME `IMMEDIATE` transaction as saving
    /// the cleaned result/progress/open point.
    #[allow(clippy::too_many_arguments)]
    pub fn run_ai_task_step_with_tx_hook<F, H>(
        &mut self,
        run_id: &str,
        start_id: &str,
        pre_start_input: &PreStartInput,
        extra_brief: &ExtraBriefInputs<'_>,
        reads_steps: &[&str],
        done_when_document: bool,
        max_tries: u32,
        person_words: &[String],
        project_areas_summary: Option<&str>,
        private_values: &[String],
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
        invoke_ai: F,
        after_save_in_tx: H,
    ) -> Result<RunnerStepOutcome>
    where
        F: FnOnce(&str) -> AiStepReply,
        H: FnOnce(&Connection, &str) -> Result<()>,
    {
        let scrubbed_brief = match self.prepare_ai_task_step(
            run_id,
            start_id,
            pre_start_input,
            extra_brief,
            reads_steps,
            person_words,
            project_areas_summary,
            private_values,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
            now,
        )? {
            PreparedAiRunnerStep::Ready { scrubbed_brief } => scrubbed_brief,
            PreparedAiRunnerStep::Early(outcome) => return Ok(outcome),
        };
        let reply = invoke_ai(&scrubbed_brief);
        self.commit_ai_task_reply(
            run_id,
            start_id,
            &pre_start_input.step_id,
            reads_steps,
            done_when_document,
            max_tries,
            private_values,
            now,
            reply,
            after_save_in_tx,
        )
    }

    /// Runs a flow `ask` step through the single pre-step gate, emitting `TypedCardShown` +
    /// `ButtonChosen` to the outside observer and validating via `approvals::validate_and_record_answer`.
    #[allow(clippy::too_many_arguments)]
    pub fn run_ask_step(
        &mut self,
        card: &ShownCard,
        no_button_ids: &[String],
        answer: &CardAnswer,
        live: &LiveWorkSnapshot,
        next_step: &str,
        question_was_locked: bool,
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<RunnerStepOutcome> {
        self.run_ask_step_with_tx_hook(
            card,
            no_button_ids,
            answer,
            live,
            next_step,
            question_was_locked,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
            now,
            |_, _| Ok(()),
        )
    }

    /// Same as [`Self::run_ask_step`], but commits `approvals::validate_and_record_answer` and
    /// `after_save_in_tx(&tx, &outcome)` inside ONE `IMMEDIATE` transaction under the per-run lock.
    #[allow(clippy::too_many_arguments)]
    pub fn run_ask_step_with_tx_hook<H>(
        &mut self,
        card: &ShownCard,
        no_button_ids: &[String],
        answer: &CardAnswer,
        live: &LiveWorkSnapshot,
        next_step: &str,
        question_was_locked: bool,
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
        after_save_in_tx: H,
    ) -> Result<RunnerStepOutcome>
    where
        H: FnOnce(&Connection, &AnswerOutcome) -> Result<()>,
    {
        if let Some(blocked) = self.pre_step_gate(
            &card.run_id,
            &card.step_id,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
        )? {
            return Ok(blocked);
        }

        let card_id = format!("ask:{}:{}", card.step_id, card.question_id);
        let open_ids: Vec<String> = card
            .open_points
            .iter()
            .map(|p| p.point_id.clone())
            .collect();
        if !self.fault_skip_card_before_answer() {
            self.observed.push(ObservedEvent::TypedCardShown {
                card_id: card_id.clone(),
                card_kind: ObservedCardKind::FlowQuestion,
                question_id: Some(card.question_id.clone()),
                no_button_ids: no_button_ids.to_vec(),
                shown_open_point_ids: if self.fault_omit_open_points_from_card() {
                    Vec::new()
                } else {
                    open_ids.clone()
                },
            });
            for pid in &open_ids {
                self.observed.push(ObservedEvent::OpenPointActiveAtCard {
                    card_id: card_id.clone(),
                    point_id: pid.clone(),
                });
            }
        }

        let outcome = global_run_locks().with_lock(&card.run_id, || -> Result<AnswerOutcome> {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let outcome =
                approvals::validate_and_record_answer(&tx, card, answer, live, next_step, now)?;
            after_save_in_tx(&tx, &outcome)?;
            tx.commit()?;
            Ok(outcome)
        })?;
        self.observed.push(ObservedEvent::ButtonChosen {
            card_id,
            question_id: answer.question_id.clone(),
            chosen_button_id: answer.choice.clone(),
            answered_by: answer.answered_by,
            recorded_as_yes: matches!(outcome, AnswerOutcome::Accepted { .. }) && answer.is_yes,
            question_was_locked,
            card_required: true,
        });
        Ok(RunnerStepOutcome::AskEvaluated(outcome))
    }

    /// Delegates to the single outbound cleaning entrypoint [`safety::clean_json_value_everywhere`]
    /// so both object keys and string values are cleaned everywhere.
    fn scrub_json_values(val: &Value, private_values: &[String]) -> Result<Value> {
        safety::clean_json_value_everywhere(val, private_values)
    }

    /// Evaluates block completion and saves the full `RunsReportRequest`-shaped payload durably
    /// BEFORE transmission:
    /// - If `meta.ends_as_done == true` and any open point exists (or open points are unreadable),
    ///   returns `NeedsPointsCard` naming both open points and every partial step from saved
    ///   results (`safety::list_partial_steps`).
    /// - Checks `one_move::save_pending_report`'s returned state: if a persisted stop prevented
    ///   saving, returns `BlockedByGate(RestartDecision::SendStoppedReport)` without emitting
    ///   `WirePayloadSent`.
    pub fn prepare_block_report(
        &mut self,
        run_id: &str,
        meta: &BlockReportMeta<'_>,
        missing_steps: Vec<String>,
        private_values: &[String],
        now: &str,
    ) -> Result<RunnerStepOutcome> {
        let partial_steps: Vec<String> = safety::list_partial_steps(self.conn, run_id)?
            .into_iter()
            .map(|s| s.step_id)
            .collect();

        if !self.fault_skip_open_point_block()
            && meta.ends_as_done
            && !open_points::can_report_finished(self.conn, run_id, true)
        {
            let open_point_ids: Vec<String> = open_points::list_points(self.conn, run_id)
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.is_open())
                .map(|p| p.point_id)
                .collect();

            let card_id = format!("points:{}", meta.block_id);
            let shown_ids = if self.fault_omit_open_points_from_card() {
                Vec::new()
            } else {
                open_point_ids.clone()
            };
            self.observed.push(ObservedEvent::TypedCardShown {
                card_id: card_id.clone(),
                card_kind: ObservedCardKind::PointsCard,
                question_id: None,
                no_button_ids: vec!["work_on_it_again".into(), "end_the_run".into()],
                shown_open_point_ids: shown_ids,
            });
            for pid in &open_point_ids {
                self.observed.push(ObservedEvent::OpenPointActiveAtCard {
                    card_id: card_id.clone(),
                    point_id: pid.clone(),
                });
            }
            return Ok(RunnerStepOutcome::NeedsPointsCard {
                open_point_ids,
                partial_steps,
            });
        }

        let wire_body = if self.fault_leak_private_text_on_wire() {
            let secret = private_values.first().cloned().unwrap_or_default();
            serde_json::json!({
                "computer": meta.computer,
                "run_id": run_id,
                "flow": meta.flow,
                "version": meta.version,
                "block": meta.block_id,
                "number": meta.number,
                "result": format!("{} {secret}", meta.result),
                "state": meta.state,
            })
            .to_string()
        } else {
            let clean_flow = safety::scan_and_clean(meta.flow, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?
                .text;
            let clean_version = safety::scan_and_clean(meta.version, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?
                .text;
            let clean_block = safety::scan_and_clean(meta.block_id, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?
                .text;
            let clean_result = safety::scan_and_clean(meta.result, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?
                .text;
            let clean_state = Self::scrub_json_values(&meta.state, private_values)?;
            serde_json::json!({
                "computer": meta.computer,
                "run_id": run_id,
                "flow": clean_flow,
                "version": clean_version,
                "block": clean_block,
                "number": meta.number,
                "result": clean_result,
                "state": clean_state,
            })
            .to_string()
        };

        let saved_state = one_move::save_pending_report(self.conn, run_id, &wire_body, now)?;
        match one_move::next_outbound_action(&saved_state) {
            one_move::OutboundAction::SendEnd => {
                return Ok(RunnerStepOutcome::BlockedByGate(RestartDecision::SendEnd));
            }
            one_move::OutboundAction::SendStoppedReport => {
                return Ok(RunnerStepOutcome::BlockedByGate(
                    RestartDecision::SendStoppedReport,
                ));
            }
            one_move::OutboundAction::HoldForLateNoCard => {
                return Ok(RunnerStepOutcome::BlockedByGate(
                    RestartDecision::WaitForLateNoCard,
                ));
            }
            one_move::OutboundAction::None => {
                return Ok(RunnerStepOutcome::BlockedByGate(
                    RestartDecision::SendStoppedReport,
                ));
            }
            one_move::OutboundAction::SendSavedReport(_) => {}
        }

        self.observed.push(ObservedEvent::WirePayloadSent {
            endpoint: "/v1/runs/report".to_owned(),
            body: wire_body.clone(),
        });

        Ok(RunnerStepOutcome::ReadyToReport {
            report_json: wire_body,
            result: meta.result.to_owned(),
            partial_steps,
            missing_steps,
        })
    }
}
