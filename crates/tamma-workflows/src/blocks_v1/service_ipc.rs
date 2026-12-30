//! Daemon IPC service methods on [`Workflows`] for `blocks.v1`:
//! `blocks_v1.status`, `blocks_v1.start`, `blocks_v1.answer`, `blocks_v1.message`,
//! `blocks_v1.stop`, `blocks_v1.list`, and `blocks_v1.report`.
//!
//! While `SUPPORTED_BLOCKS_V1_PIECE == 0`, `blocks_v1_start` always refuses with
//! [`UNSUPPORTED_MESSAGE`].

use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Result, WorkflowError};
use crate::service::Workflows;

use super::approvals::{self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, ShownCard};
use super::choice_with_words::{self, WordsRequirement};
use super::one_move::{self, OutboundAction};
use super::open_points;
use super::open_wish;
use super::restart_recovery::{self, LocalRunState};
use super::safety;
use super::{FORM_NAME, FORM_VERSION, SUPPORTED_BLOCKS_V1_PIECE, UNSUPPORTED_MESSAGE};

const fn is_piece_enabled(piece: u32) -> bool {
    piece >= 1
}

fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "2026-01-01T00:00:00Z".to_owned())
}

#[derive(Debug, Deserialize)]
struct StopParams {
    run_id: String,
    #[serde(default)]
    late_no_stop_report_json: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessageParams {
    run_id: String,
    wish_id: String,
    text: String,
    #[serde(default)]
    private_values: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ReportParams {
    run_id: String,
}

#[derive(Debug, Deserialize)]
struct LateNoParams {
    run_id: String,
    #[serde(default)]
    last_question_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CheckTextParams {
    run_id: String,
    step_id: String,
    version: u32,
}

#[derive(Debug, Deserialize)]
struct ShownOpenPointParam {
    point_id: String,
    kind: String,
    version: u32,
}

#[derive(Debug, Deserialize)]
struct AnswerParams {
    run_id: String,
    question_id: String,
    step_id: String,
    choice: String,
    #[serde(default)]
    is_yes: bool,
    #[serde(default)]
    tick_checked: bool,
    #[serde(default)]
    words: Option<String>,
    #[serde(default)]
    shown_version: u32,
    #[serde(default)]
    shown_digest: String,
    #[serde(default)]
    shown_open_points: Option<Vec<ShownOpenPointParam>>,
    #[serde(default)]
    live_version: Option<u32>,
    #[serde(default)]
    live_digest: Option<String>,
    #[serde(default)]
    work_showable: bool,
    #[serde(default)]
    next_step: String,
    #[serde(default)]
    private_values: Vec<String>,
}

impl Workflows {
    /// `blocks_v1.status`: reports supported contract version and piece gate.
    pub fn blocks_v1_status(&self) -> Result<Value> {
        Ok(json!({
            "form": FORM_NAME,
            "form_version": FORM_VERSION,
            "supported_piece": SUPPORTED_BLOCKS_V1_PIECE,
            "enabled": is_piece_enabled(SUPPORTED_BLOCKS_V1_PIECE),
        }))
    }

    /// `blocks_v1.start`: always refuses while `SUPPORTED_BLOCKS_V1_PIECE == 0`.
    pub fn blocks_v1_start(&self, _raw: Value) -> Result<Value> {
        if !is_piece_enabled(SUPPORTED_BLOCKS_V1_PIECE) {
            return Err(WorkflowError::invalid(UNSUPPORTED_MESSAGE));
        }
        Err(WorkflowError::invalid(UNSUPPORTED_MESSAGE))
    }

    /// `blocks_v1.stop`: persists either the Stop button (`SendEnd`) or late-no "Stop it"
    /// (`SendStoppedReport`) atomically under the per-run lock.
    pub fn blocks_v1_stop(&self, raw: Value) -> Result<Value> {
        let p: StopParams = serde_json::from_value(raw)
            .map_err(|e| WorkflowError::invalid(format!("invalid blocks_v1.stop params: {e}")))?;
        let now = now_iso();
        let st = self.with_conn_mut(|conn| {
            if let Some(stopped_json) = p.late_no_stop_report_json.as_deref() {
                one_move::record_late_no_stop_it(conn, &p.run_id, stopped_json, &now)
            } else {
                one_move::record_person_stop(conn, &p.run_id, &now)
            }
        })?;
        let outbound = match one_move::next_outbound_action(&st) {
            OutboundAction::SendEnd => "end",
            OutboundAction::SendStoppedReport => "stopped_report",
            OutboundAction::HoldForLateNoCard => "hold_for_late_no",
            OutboundAction::SendSavedReport(_) => "saved_report",
            OutboundAction::None => "none",
        };
        Ok(json!({
            "run_id": p.run_id,
            "stopped_by_person": st.stopped_by_person,
            "late_no_stop_pressed": st.late_no_stop_pressed,
            "outbound": outbound,
        }))
    }

    /// `blocks_v1.message`: records a person's message beside a run (if a report is in flight,
    /// holds it as `pending_message`; otherwise records an open wish).
    pub fn blocks_v1_message(&self, raw: Value) -> Result<Value> {
        let p: MessageParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.message params: {e}"))
        })?;
        let now = now_iso();
        let cleaned = safety::scan_and_clean(&p.text, &p.private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text;
        self.with_conn_mut(|conn| {
            let st = one_move::load_state(conn, &p.run_id)?;
            if st.report_in_flight {
                one_move::record_message_during_report(conn, &p.run_id, &cleaned, &now)?;
                return Ok(json!({
                    "run_id": p.run_id,
                    "held_during_report": true,
                }));
            }
            open_wish::record_open_wish(
                conn,
                &p.run_id,
                &p.wish_id,
                &cleaned,
                None,
                false,
                &p.private_values,
                &now,
            )?;
            Ok(json!({
                "run_id": p.run_id,
                "wish_id": p.wish_id,
                "held_during_report": false,
            }))
        })
    }

    /// `blocks_v1.answer`: validates and durably records a person's answer (plus optional cleaned
    /// words). Fails closed whenever `work_showable` is false or the live/shown snapshots are
    /// missing for a `yes` or checked tick.
    pub fn blocks_v1_answer(&self, raw: Value) -> Result<Value> {
        let p: AnswerParams = serde_json::from_value(raw)
            .map_err(|e| WorkflowError::invalid(format!("invalid blocks_v1.answer params: {e}")))?;
        let now = now_iso();

        // Clean any supplied words BEFORE writing anything so raw private values can never land
        // in `blocks_v1_answers` and a cleaning failure aborts cleanly before any DB write.
        let cleaned_words = match p.words.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
            Some(raw_w) => Some(
                safety::scan_and_clean(raw_w, &p.private_values)
                    .map_err(|e| WorkflowError::invalid(e.reason))?
                    .text,
            ),
            None => None,
        };

        // Explicit fail-closed rejection when `yes` or a checked tick arrives without a live work
        // snapshot or without the shown open-point snapshot (never rely on u32::MAX wraparound).
        let missing_live = p.live_version.is_none() || p.live_digest.is_none();
        let missing_shown_points = p.shown_open_points.is_none();
        if (p.is_yes || p.tick_checked) && !p.work_showable {
            return Ok(json!({
                "run_id": p.run_id,
                "question_id": p.question_id,
                "status": "refused_unshowable",
            }));
        }
        if (p.is_yes || p.tick_checked) && (missing_live || missing_shown_points) {
            return Ok(json!({
                "run_id": p.run_id,
                "question_id": p.question_id,
                "status": "void_reask",
            }));
        }

        let shown_open_points: Vec<approvals::OpenPointSnapshot> = p
            .shown_open_points
            .unwrap_or_default()
            .into_iter()
            .map(|pt| {
                let kind = open_points::kind_from_str(&pt.kind).ok_or_else(|| {
                    WorkflowError::invalid(format!("unknown open point kind `{}`", pt.kind))
                })?;
                Ok(approvals::OpenPointSnapshot {
                    point_id: pt.point_id,
                    kind,
                    version: pt.version,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        self.with_conn_mut(|conn| {
            let live_open_points: Vec<approvals::OpenPointSnapshot> =
                open_points::list_points(conn, &p.run_id)?
                    .into_iter()
                    .filter(|pt| pt.is_open())
                    .map(|pt| approvals::OpenPointSnapshot {
                        point_id: pt.point_id,
                        kind: pt.kind,
                        version: pt.subject_version,
                    })
                    .collect();
            let card = ShownCard {
                run_id: p.run_id.clone(),
                question_id: p.question_id.clone(),
                step_id: p.step_id.clone(),
                shown_version: p.shown_version,
                shown_digest: p.shown_digest.clone(),
                work_showable: p.work_showable,
                open_points: shown_open_points,
                is_points_card: false,
                tick_default: false,
            };
            let live = LiveWorkSnapshot {
                version: p.live_version.unwrap_or(p.shown_version),
                digest: p.live_digest.unwrap_or_else(|| p.shown_digest.clone()),
                open_points: live_open_points,
            };
            let ans = CardAnswer {
                question_id: p.question_id.clone(),
                choice: p.choice.clone(),
                is_yes: p.is_yes,
                tick_checked: p.tick_checked,
                words: cleaned_words.clone(),
                answered_by: Answerer::Person,
                opens_new_point: false,
            };
            let next_step = if p.next_step.is_empty() {
                "next"
            } else {
                p.next_step.as_str()
            };
            let outcome =
                approvals::validate_and_record_answer(conn, &card, &ans, &live, next_step, &now)?;
            let content_changed_before_handling =
                matches!(outcome, AnswerOutcome::VoidReask { .. });
            if matches!(
                outcome,
                AnswerOutcome::Accepted { .. } | AnswerOutcome::VoidReask { .. }
            ) {
                if let Some(words) = cleaned_words.as_deref() {
                    let _ = choice_with_words::handle_choice_with_words(
                        conn,
                        &p.run_id,
                        &format!("w:{}:{}", p.question_id, uuid::Uuid::new_v4()),
                        &p.question_id,
                        &p.choice,
                        !p.is_yes,
                        WordsRequirement::MayStayEmpty,
                        Some(words),
                        Answerer::Person,
                        content_changed_before_handling,
                        &p.private_values,
                        &now,
                    )?;
                }
            }
            let status = match &outcome {
                AnswerOutcome::Accepted { .. } => "accepted",
                AnswerOutcome::VoidReask { .. } => "void_reask",
                AnswerOutcome::RefusedUnshowable => "refused_unshowable",
                AnswerOutcome::RefusedNeedsPerson { .. } => "refused_needs_person",
            };
            Ok(json!({
                "run_id": p.run_id,
                "question_id": p.question_id,
                "status": status,
            }))
        })
    }

    /// `blocks_v1.list`: lists local `blocks.v1` runs and their recovery/display status.
    pub fn blocks_v1_list(&self) -> Result<Value> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT run_id, local_state, updated_at
                 FROM blocks_v1_run_recovery
                 ORDER BY updated_at DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let run_id: String = r.get(0)?;
                    let state_str: String = r.get(1)?;
                    let updated_at: String = r.get(2)?;
                    let st = LocalRunState::from_str_checked(&state_str);
                    Ok(json!({
                        "run_id": run_id,
                        "local_state": st.as_str(),
                        "display_status": st.display_status(),
                        "updated_at": updated_at,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({ "runs": rows }))
        })
    }

    /// `blocks_v1.report`: builds the local end-report payload for `run_id` from durable saved
    /// results (`partial_steps`), open points, and local recovery state.
    pub fn blocks_v1_report(&self, raw: Value) -> Result<Value> {
        let p: ReportParams = serde_json::from_value(raw)
            .map_err(|e| WorkflowError::invalid(format!("invalid blocks_v1.report params: {e}")))?;
        self.read(|conn| {
            let local_state = restart_recovery::get_local_run_state(conn, &p.run_id)?
                .unwrap_or(LocalRunState::Open);
            let partial_steps: Vec<String> = safety::list_partial_steps(conn, &p.run_id)?
                .into_iter()
                .map(|s| s.step_id)
                .collect();
            let open_pts: Vec<Value> = open_points::list_points(conn, &p.run_id)?
                .into_iter()
                .filter(|pt| pt.is_open())
                .map(|pt| {
                    json!({
                        "point_id": pt.point_id,
                        "reason": pt.reason,
                        "showable": pt.showable,
                    })
                })
                .collect();
            let outside_changes: Vec<String> = {
                let mut stmt = conn.prepare(
                    "SELECT paths_summary FROM blocks_v1_outside_changes
                     WHERE run_id = ?1
                     ORDER BY recorded_at ASC",
                )?;
                let rows = stmt
                    .query_map(params![p.run_id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            Ok(json!({
                "run_id": p.run_id,
                "outcome": local_state.as_str(),
                "partial_steps": partial_steps,
                "open_points": open_pts,
                "outside_changes": outside_changes,
            }))
        })
    }

    /// `blocks_v1.late_no`: applies late-No semantics via [`one_move::apply_late_no`] (either
    /// reverting an unbegun yes or holding for "Stop it" / "Let it finish").
    pub fn blocks_v1_late_no(&self, raw: Value) -> Result<Value> {
        let p: LateNoParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.late_no params: {e}"))
        })?;
        let now = now_iso();
        let outcome = self.with_conn_mut(|conn| {
            one_move::apply_late_no(conn, &p.run_id, p.last_question_id.as_deref(), &now)
        })?;
        match outcome {
            one_move::LateNoOutcome::RevertedToQuestionWithNo => Ok(json!({
                "run_id": p.run_id,
                "outcome": "reverted_to_question_with_no",
            })),
            one_move::LateNoOutcome::HeldForPersonDecision { .. } => Ok(json!({
                "run_id": p.run_id,
                "outcome": "held_for_person_decision",
            })),
        }
    }

    /// `blocks_v1.check_text`: fetches the exact cleaned check text saved for `(run_id, step_id,
    /// version)` so end-report "who checked" links display the real check text for that version.
    pub fn blocks_v1_check_text(&self, raw: Value) -> Result<Value> {
        let p: CheckTextParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.check_text params: {e}"))
        })?;
        self.read(|conn| {
            let row: Option<(String, bool)> =
                rusqlite::OptionalExtension::optional(conn.query_row(
                    "SELECT text, is_only_a_part
                 FROM blocks_v1_texts
                 WHERE run_id = ?1 AND step_id = ?2 AND version = ?3",
                    params![p.run_id, p.step_id, i64::from(p.version)],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)),
                ))?;
            match row {
                Some((text, is_only_a_part)) => Ok(json!({
                    "run_id": p.run_id,
                    "step_id": p.step_id,
                    "version": p.version,
                    "found": true,
                    "text": text,
                    "is_only_a_part": is_only_a_part,
                })),
                None => Ok(json!({
                    "run_id": p.run_id,
                    "step_id": p.step_id,
                    "version": p.version,
                    "found": false,
                    "text": Value::Null,
                })),
            }
        })
    }
}
