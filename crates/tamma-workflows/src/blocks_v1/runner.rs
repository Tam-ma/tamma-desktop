//! `blocks.v1` piece-1 block runner with a single mandatory pre-step gate.
//!
//! Every step of every kind (`task`, `check`, `ask`, `look`, `record`) enters through ONE place
//! ([`BlockRunner::pre_step_gate`]):
//! 1. Priority order (`stop` > `late_no_hold` > `withdrawal` > `pending_message` > restart `where`
//!    / unfinished old AI check).
//! 2. Piece-2 private-places check hook ([`check_private_places_hook`], reserved so piece 2 drops
//!    into the single gate without adding any second path).
//! 3. Guarantee rules (`pre_start`, `refusals`, `safety` scrubbing, `who_checks`,
//!    `orchestrator_boundary`, `open_points`, `step_progress`).
//! 4. Step execution and durable persistence before emitting any card or server report.

use rusqlite::Connection;
use serde_json::Value;

use crate::error::Result;

use super::approvals::OpenPointKind;
use super::observer::{ObservedCardKind, ObservedEvent};
use super::one_move;
use super::open_points::{self, OpenPoint};
use super::pre_start::{self, PreStartDecision, PreStartInput};
use super::restart_recovery::{self, RestartDecision, ServerCapabilitiesState};
use super::safety::{self, SavedTextVersion};
use super::step_progress::{self, AssembledBrief, StepBriefInputs, TryAttemptOutcome};
use super::validator;
use super::SUPPORTED_BLOCKS_V1_PIECE;

/// Piece-2 hook called inside the single pre-step gate before every step of every kind.
/// In piece 1 this is a no-op returning `Ok(())`; piece 2 wires the private-places check here.
pub fn check_private_places_hook(_run_id: &str, _step_id: &str) -> Result<()> {
    Ok(())
}

/// Optional test-only fault switches for planted-fault verification against the outside observer.
/// Always [`RunnerFaults::none()`] in production.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunnerFaults {
    pub skip_pre_ai_refusal_check: bool,
    pub skip_pre_ai_scrub: bool,
    pub skip_card_before_answer: bool,
    pub omit_open_points_from_card: bool,
    pub leak_private_text_on_wire: bool,
}

impl RunnerFaults {
    pub const fn none() -> Self {
        Self {
            skip_pre_ai_refusal_check: false,
            skip_pre_ai_scrub: false,
            skip_card_before_answer: false,
            omit_open_points_from_card: false,
            leak_private_text_on_wire: false,
        }
    }
}

/// Outcome of a mock or real AI step attempt handed back to the runner.
#[derive(Debug, Clone, PartialEq, Eq)]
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
}

/// Outcome of a single runner tick through the unified pre-step gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerStepOutcome {
    /// Stopped by priority gate (restart `where`, old AI card, stop button, late-no, or
    /// server capability rollback).
    BlockedByGate(RestartDecision),
    /// Pre-start check refused launching the AI and produced a card (or handover).
    PreStartBlocked(PreStartDecision),
    /// Step brief exceeded AI context window without silent truncation.
    BriefTooLong {
        total_bytes: usize,
        max_bytes: usize,
    },
    /// Step completed and saved a cleaned result version.
    StepSaved {
        saved: SavedTextVersion,
        next_route_key: String,
    },
    /// Step produced a `blocked` reply (shown on next card, handed to next try, never a result).
    StepBlocked { cleaned_explanation: String },
    /// Step failed or lacked required `done_when: document`; try counter updated (`077-failure-back`
    /// rule enforced).
    StepRetryOrFailedCard { try_count: u32, cap_reached: bool },
    /// Block is ready to report `result` to the server (saved in `pending_report` first).
    ReadyToReport {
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

/// Stateful piece-1 block runner bound to a SQLite connection and an external observer sink.
pub struct BlockRunner<'a> {
    conn: &'a mut Connection,
    supported_piece: u32,
    faults: RunnerFaults,
    observed: Vec<ObservedEvent>,
    /// Tracks steps that previously said `done` without a required `done_when: document`
    /// (`cases/077-failure-back`: only a retry that says `done` AND brings the document resets
    /// the failed-try count).
    awaiting_missing_document: std::collections::HashSet<String>,
}

impl<'a> BlockRunner<'a> {
    /// Creates a production runner using `SUPPORTED_BLOCKS_V1_PIECE` and no injected faults.
    pub fn new(conn: &'a mut Connection) -> Self {
        Self {
            conn,
            supported_piece: SUPPORTED_BLOCKS_V1_PIECE,
            faults: RunnerFaults::none(),
            observed: Vec::new(),
            awaiting_missing_document: std::collections::HashSet::new(),
        }
    }

    /// Creates a runner with an explicit supported piece (for piece-1 playback tests while
    /// `SUPPORTED_BLOCKS_V1_PIECE` stays `0`) and optional planted faults.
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
            awaiting_missing_document: std::collections::HashSet::new(),
        }
    }

    /// Returns the externally recorded transcript events for auditing with
    /// [`super::observer::audit_transcript`].
    pub fn observed_events(&self) -> &[ObservedEvent] {
        &self.observed
    }

    /// Validates a flow JSON against this runner's `supported_piece` before anything starts.
    pub fn validate_flow(&self, flow_json: &Value) -> std::result::Result<(), RunnerStepOutcome> {
        match validator::validate_flow_for_piece(flow_json, self.supported_piece) {
            Ok(()) => Ok(()),
            Err(err) => Err(RunnerStepOutcome::ValidationRejected {
                code: err.code,
                message: err.message,
            }),
        }
    }

    /// THE SINGLE PRE-STEP GATE: every step of every kind MUST pass through here first.
    ///
    /// 1. Restart / capability / stop / late-no priority check.
    /// 2. Piece-2 private-places hook.
    fn pre_step_gate(
        &mut self,
        run_id: &str,
        step_id: &str,
        server_caps: ServerCapabilitiesState,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
    ) -> Result<Option<RunnerStepOutcome>> {
        let decision = restart_recovery::decide_after_restart(
            self.conn,
            run_id,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
        )?;
        if decision != RestartDecision::ContinueRun {
            return Ok(Some(RunnerStepOutcome::BlockedByGate(decision)));
        }
        check_private_places_hook(run_id, step_id)?;
        Ok(None)
    }

    /// Executes one AI `task` step through the single pre-step gate, pre-start check, brief
    /// assembly (preserving `[only a part]` marks from saved results), `done_when: document`
    /// `077-failure-back` accounting, and durable result persistence.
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
        if let Some(blocked) = self.pre_step_gate(
            run_id,
            &pre_start_input.step_id,
            server_caps,
            where_checked_this_session,
            old_ai_confirmed_gone,
        )? {
            return Ok(blocked);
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

        let brief = step_progress::assemble_step_brief(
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
        )?;
        let brief_text = match brief {
            AssembledBrief::Ready { text } => text,
            AssembledBrief::TooLongForAi {
                total_bytes,
                max_bytes,
            } => {
                return Ok(RunnerStepOutcome::BriefTooLong {
                    total_bytes,
                    max_bytes,
                });
            }
        };

        // Single-use pre-AI refusal lookup & scrubbing recorded for the outside observer.
        if !self.faults.skip_pre_ai_refusal_check {
            let pre_outcome =
                pre_start::check_and_record_ai_start(self.conn, pre_start_input, start_id, now)?;
            self.observed.push(ObservedEvent::PreAiRefusalChecked {
                start_id: start_id.to_owned(),
            });
            if !matches!(pre_outcome, PreStartDecision::StartRecorded { .. }) {
                return Ok(RunnerStepOutcome::PreStartBlocked(pre_outcome));
            }
        }
        if !self.faults.skip_pre_ai_scrub {
            let _ = safety::scan_and_clean(&brief_text, private_values);
            self.observed.push(ObservedEvent::PreAiScrubbed {
                start_id: start_id.to_owned(),
            });
        }
        self.observed.push(ObservedEvent::AiStarted {
            start_id: start_id.to_owned(),
            is_orchestrator: pre_start_input.is_orchestrator,
        });

        let reply = invoke_ai(&brief_text);

        // Mark AI start finished now that the invocation returned.
        let _ = pre_start::mark_ai_start_finished(self.conn, start_id, now);

        match reply {
            AiStepReply::Done { text, has_document } => {
                if done_when_document && !has_document {
                    // `077-failure-back`: step said `done` without the required document.
                    self.awaiting_missing_document
                        .insert(pre_start_input.step_id.clone());
                    let attempt = step_progress::record_step_try(
                        self.conn,
                        run_id,
                        &pre_start_input.step_id,
                        None,
                        max_tries,
                        now,
                    )?;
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
                // Genuine `done` (with document when required) clears missing-document wait and
                // resets try count via new digest.
                self.awaiting_missing_document
                    .remove(&pre_start_input.step_id);
                let saved = safety::save_cleaned_version_with_part_flag(
                    self.conn,
                    run_id,
                    &pre_start_input.step_id,
                    &text,
                    false,
                    private_values,
                    now,
                )?;
                let _ = step_progress::record_step_try(
                    self.conn,
                    run_id,
                    &pre_start_input.step_id,
                    Some(&saved.sha256),
                    max_tries,
                    now,
                )?;
                Ok(RunnerStepOutcome::StepSaved {
                    saved,
                    next_route_key: "done".to_owned(),
                })
            }
            AiStepReply::OnlyAPart { text } => {
                // Save with `is_only_a_part = true` directly on the result AND record a `Part`
                // open point so cards and reports always track it.
                let saved = safety::save_cleaned_version_with_part_flag(
                    self.conn,
                    run_id,
                    &pre_start_input.step_id,
                    &text,
                    true,
                    private_values,
                    now,
                )?;
                open_points::save_step_work_and_points(
                    self.conn,
                    run_id,
                    None,
                    &[OpenPoint {
                        run_id: run_id.to_owned(),
                        point_id: format!("part:{}", pre_start_input.step_id),
                        kind: OpenPointKind::Part,
                        reason: format!("step `{}` made only a part", pre_start_input.step_id),
                        subject_key: pre_start_input.step_id.clone(),
                        subject_version: saved.version,
                        settled_for_version: None,
                        settled_for_good: false,
                        showable: true,
                    }],
                    false,
                    now,
                )?;
                Ok(RunnerStepOutcome::StepSaved {
                    saved,
                    next_route_key: "a_part".to_owned(),
                })
            }
            AiStepReply::Blocked { explanation } => {
                let cleaned = step_progress::record_blocked_text(
                    self.conn,
                    run_id,
                    &pre_start_input.step_id,
                    &explanation,
                    private_values,
                    now,
                )?;
                Ok(RunnerStepOutcome::StepBlocked {
                    cleaned_explanation: cleaned,
                })
            }
            AiStepReply::Failed { maybe_text } => {
                // `cases/077-failure-back`: if this step previously said `done` without a
                // required `done_when: document`, a `failed` retry (even with a document or new
                // work) NEVER resets the failed-try count!
                let digest_for_try = if self
                    .awaiting_missing_document
                    .contains(&pre_start_input.step_id)
                {
                    None
                } else {
                    maybe_text
                        .as_deref()
                        .filter(|t| !t.trim().is_empty())
                        .map(|t| safety::sha256_hex(t.as_bytes()))
                };
                let attempt = step_progress::record_step_try(
                    self.conn,
                    run_id,
                    &pre_start_input.step_id,
                    digest_for_try.as_deref(),
                    max_tries,
                    now,
                )?;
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
        }
    }

    /// Evaluates block completion before sending a server report:
    /// - If `ends_as_done == true` and any open point exists (or open points are unreadable),
    ///   returns `NeedsPointsCard` naming both open points and every partial step from saved
    ///   results (`safety::list_partial_steps`).
    /// - Otherwise saves the outbound report in `one_move::save_pending_report` BEFORE returning
    ///   `ReadyToReport` (naming both `partial_steps` from saved results and `missing_steps`).
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_block_report(
        &mut self,
        run_id: &str,
        block_id: &str,
        result: &str,
        ends_as_done: bool,
        missing_steps: Vec<String>,
        private_values: &[String],
        now: &str,
    ) -> Result<RunnerStepOutcome> {
        let partial_steps: Vec<String> = safety::list_partial_steps(self.conn, run_id)?
            .into_iter()
            .map(|s| s.step_id)
            .collect();

        if ends_as_done && !open_points::can_report_finished(self.conn, run_id, true) {
            let open_point_ids: Vec<String> = open_points::list_points(self.conn, run_id)
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.is_open())
                .map(|p| p.point_id)
                .collect();

            let card_id = format!("points:{block_id}");
            let shown_ids = if self.faults.omit_open_points_from_card {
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

        let report_payload = serde_json::json!({
            "run_id": run_id,
            "block": block_id,
            "result": result,
            "partial_steps": partial_steps,
            "missing_steps": missing_steps,
        })
        .to_string();

        let wire_body = if self.faults.leak_private_text_on_wire {
            let secret = private_values.first().cloned().unwrap_or_default();
            format!("{report_payload} {secret}")
        } else {
            safety::scan_and_clean(&report_payload, private_values)
                .map(|c| c.text)
                .unwrap_or_else(|_| report_payload.clone())
        };

        one_move::save_pending_report(self.conn, run_id, &wire_body, now)?;
        self.observed.push(ObservedEvent::WirePayloadSent {
            endpoint: "/v1/runs/report".to_owned(),
            body: wire_body,
        });

        Ok(RunnerStepOutcome::ReadyToReport {
            result: result.to_owned(),
            partial_steps,
            missing_steps,
        })
    }
}
