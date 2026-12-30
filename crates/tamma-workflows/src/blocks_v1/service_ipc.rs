//! Daemon IPC service methods on [`Workflows`] for `blocks.v1`:
//! `blocks_v1.status`, `blocks_v1.start`, `blocks_v1.answer`, `blocks_v1.message`,
//! `blocks_v1.stop`, `blocks_v1.list`, `blocks_v1.report`, `blocks_v1.late_no`, and
//! `blocks_v1.check_text`.
//!
//! Security & authority invariant:
//! - The daemon creates and persists every open card in `blocks_v1_open_cards` (recording `run_id`,
//!   `card_kind`, `question_id`, canonical `step_id`, `reads`, `shown_version`, `shown_digest`,
//!   `shown_open_points`, `work_showable`, button definitions, and the pre-answer driver state).
//! - The window sends back ONLY `{ card_id, button_id, tick_checked, words }` on `blocks_v1.answer`
//!   and `{ run_id }` on `blocks_v1.stop` / `blocks_v1.late_no`.
//! - Everything else (live work version/digest, live open points, button meaning, private values,
//!   open-run status, and `stopped` report construction) is read or built by the daemon itself at
//!   handling time.
//! - While `SUPPORTED_BLOCKS_V1_PIECE == 0`, `blocks_v1_start` always refuses with
//!   [`UNSUPPORTED_MESSAGE`].

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Result, WorkflowError};
use crate::service::Workflows;

use super::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, OpenPointSnapshot, ShownCard,
};
use super::choice_with_words::{self, WordsRequirement};
use super::driver::{self, PersistedDriverState};
use super::one_move::{self, BegunState, LateNoOutcome, OutboundAction};
use super::open_points;
use super::open_wish;
use super::refusals;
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

/// Ensures `blocks_v1_open_cards` exists so every card presented to the window is backed by an
/// authoritative daemon record.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_open_cards (
            card_id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            card_kind TEXT NOT NULL,
            question_id TEXT NOT NULL,
            step_id TEXT NOT NULL,
            reads_json TEXT NOT NULL,
            shown_version INTEGER NOT NULL,
            shown_digest TEXT NOT NULL,
            shown_open_points_json TEXT NOT NULL,
            work_showable INTEGER NOT NULL,
            buttons_json TEXT NOT NULL,
            previous_driver_state_json TEXT,
            settled_point_ids_json TEXT,
            answered INTEGER NOT NULL DEFAULT 0,
            answered_choice TEXT,
            answered_at TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_blocks_v1_open_cards_run
            ON blocks_v1_open_cards (run_id, answered, answered_at);",
    )?;
    Ok(())
}

/// Authoritative button definition saved with an open flow-question card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCardButton {
    pub id: String,
    pub is_yes: bool,
    pub is_no: bool,
    /// `"none"`, `"may_stay_empty"`, or `"must_be_filled"`.
    pub takes_words: String,
    pub next_step: String,
}

/// Serializable snapshot of an open point stored on a saved open card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredOpenPointSnapshot {
    point_id: String,
    kind: String,
    version: u32,
}

/// Daemon specification used to open and persist an authoritative card in `blocks_v1_open_cards`.
#[derive(Debug, Clone)]
pub struct OpenCardSpec {
    pub card_id: String,
    pub run_id: String,
    pub card_kind: String,
    pub question_id: String,
    pub step_id: String,
    pub reads: Vec<String>,
    pub work_showable: bool,
    pub buttons: Vec<SavedCardButton>,
}

/// Exhaustive action table for every button of every non-flow app card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppCardAction {
    EndTheRun,
    LateNoStopIt,
    LateNoLetItFinish,
    LookAgain,
    TryAgain,
    ChooseAnotherAi,
    UseSameModelFresh,
    LetSameAiCheck,
    WaitForAi,
    GoOnWithoutIt,
    TakeItAsItIs,
    WorkOnItAgain,
}

impl AppCardAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EndTheRun => "end_the_run",
            Self::LateNoStopIt => "stop_it",
            Self::LateNoLetItFinish => "let_it_finish",
            Self::LookAgain => "look_again",
            Self::TryAgain => "try_again",
            Self::ChooseAnotherAi => "choose_another_ai",
            Self::UseSameModelFresh => "use_same_model_fresh",
            Self::LetSameAiCheck => "let_same_ai_check",
            Self::WaitForAi => "wait",
            Self::GoOnWithoutIt => "go_on_without_it",
            Self::TakeItAsItIs => "take_it_as_is",
            Self::WorkOnItAgain => "work_on_it_again",
        }
    }
}

/// Single canonical `(card_kind, button_id) -> AppCardAction` lookup table.
/// Every button on every app card MUST resolve here; unknown pairs return `None`.
pub fn resolve_app_card_action(card_kind: &str, button_id: &str) -> Option<AppCardAction> {
    match (card_kind, button_id) {
        ("run_damaged", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("unreadable_store", "try_again") => Some(AppCardAction::TryAgain),
        ("unreadable_store", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("private_value_found", "try_again") => Some(AppCardAction::TryAgain),
        ("private_value_found", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("old_ai_running", "look_again") => Some(AppCardAction::LookAgain),
        ("old_ai_running", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("where_block_mismatch", "look_again") => Some(AppCardAction::LookAgain),
        ("where_block_mismatch", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("waiting_for_provider", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
        ("waiting_for_provider", "wait") => Some(AppCardAction::WaitForAi),
        ("waiting_for_provider", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("before_ai_start", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
        ("before_ai_start", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("who_checks", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
        ("who_checks", "same_model_fresh") => Some(AppCardAction::UseSameModelFresh),
        ("who_checks", "let_same_ai_check") => Some(AppCardAction::LetSameAiCheck),
        ("who_checks", "wait") => Some(AppCardAction::WaitForAi),
        ("who_checks", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("unreadable_message", "try_again") => Some(AppCardAction::TryAgain),
        ("unreadable_message", "go_on_without_it") => Some(AppCardAction::GoOnWithoutIt),
        ("unreadable_message", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("failed_step", "try_again") => Some(AppCardAction::TryAgain),
        ("failed_step", "go_on_without_it") => Some(AppCardAction::GoOnWithoutIt),
        ("failed_step", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("points_card", "take_it_as_is") => Some(AppCardAction::TakeItAsItIs),
        ("points_card", "work_on_it_again") => Some(AppCardAction::WorkOnItAgain),
        ("points_card", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("late_no", "stop_it") => Some(AppCardAction::LateNoStopIt),
        ("late_no", "let_it_finish") => Some(AppCardAction::LateNoLetItFinish),
        ("circle_limit", "end_the_run") => Some(AppCardAction::EndTheRun),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StopParams {
    run_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageParams {
    run_id: String,
    wish_id: String,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportParams {
    run_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LateNoParams {
    run_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckTextParams {
    run_id: String,
    step_id: String,
    version: u32,
}

/// The ONLY fields the window may send when answering a `blocks.v1` card.
/// Every security-sensitive fact (`run_id`, `is_yes`, `work_showable`, `shown_*`, `live_*`,
/// `step_id`, `next_step`, `private_values`) is owned and read by the daemon itself.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerParams {
    card_id: String,
    button_id: String,
    #[serde(default)]
    tick_checked: bool,
    #[serde(default)]
    words: Option<String>,
}

struct SavedOpenCardRow {
    card_id: String,
    run_id: String,
    card_kind: String,
    question_id: String,
    step_id: String,
    reads: Vec<String>,
    shown_version: u32,
    shown_digest: String,
    shown_open_points: Vec<OpenPointSnapshot>,
    work_showable: bool,
    buttons: Vec<SavedCardButton>,
    previous_driver_state_json: Option<String>,
    settled_point_ids_json: Option<String>,
    answered: bool,
}

fn load_open_card(conn: &Connection, card_id: &str) -> Result<Option<SavedOpenCardRow>> {
    type RawRow = (
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
        i64,
    );
    let row: Option<RawRow> = conn
        .query_row(
            "SELECT card_id, run_id, card_kind, question_id, step_id, reads_json,
                    shown_version, shown_digest, shown_open_points_json, work_showable,
                    buttons_json, previous_driver_state_json, settled_point_ids_json, answered
             FROM blocks_v1_open_cards
             WHERE card_id = ?1",
            params![card_id],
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
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                ))
            },
        )
        .optional()?;
    let Some((
        card_id,
        run_id,
        card_kind,
        question_id,
        step_id,
        reads_json,
        shown_version,
        shown_digest,
        shown_open_points_json,
        work_showable,
        buttons_json,
        previous_driver_state_json,
        settled_point_ids_json,
        answered,
    )) = row
    else {
        return Ok(None);
    };
    let reads: Vec<String> = serde_json::from_str(&reads_json)
        .map_err(|e| WorkflowError::invalid(format!("corrupt card reads: {e}")))?;
    let stored_pts: Vec<StoredOpenPointSnapshot> = serde_json::from_str(&shown_open_points_json)
        .map_err(|e| WorkflowError::invalid(format!("corrupt card open points: {e}")))?;
    let mut shown_open_points = Vec::with_capacity(stored_pts.len());
    for pt in stored_pts {
        let kind = open_points::kind_from_str(&pt.kind).ok_or_else(|| {
            WorkflowError::invalid(format!("unknown open point kind `{}`", pt.kind))
        })?;
        shown_open_points.push(OpenPointSnapshot {
            point_id: pt.point_id,
            kind,
            version: pt.version,
        });
    }
    let buttons: Vec<SavedCardButton> = serde_json::from_str(&buttons_json)
        .map_err(|e| WorkflowError::invalid(format!("corrupt card buttons: {e}")))?;
    Ok(Some(SavedOpenCardRow {
        card_id,
        run_id,
        card_kind,
        question_id,
        step_id,
        reads,
        shown_version: u32::try_from(shown_version).unwrap_or(0),
        shown_digest,
        shown_open_points,
        work_showable: work_showable != 0,
        buttons,
        previous_driver_state_json,
        settled_point_ids_json,
        answered: answered != 0,
    }))
}

fn load_last_answered_flow_card(
    conn: &Connection,
    run_id: &str,
) -> Result<Option<SavedOpenCardRow>> {
    let cid: Option<String> = conn
        .query_row(
            "SELECT card_id
             FROM blocks_v1_open_cards
             WHERE run_id = ?1 AND card_kind = 'flow_question' AND answered = 1
             ORDER BY answered_at DESC, rowid DESC
             LIMIT 1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    match cid {
        Some(id) => load_open_card(conn, &id),
        None => Ok(None),
    }
}

fn compute_sqlite_reads_snapshot(
    conn: &Connection,
    run_id: &str,
    reads: &[String],
) -> Result<(u32, String)> {
    let mut ver_sum = 0u32;
    let mut digest_input = String::new();
    for step in reads {
        if let Some(saved) = safety::latest_version(conn, run_id, step)? {
            ver_sum = ver_sum.saturating_add(saved.version);
            digest_input.push_str(step);
            digest_input.push(':');
            digest_input.push_str(&saved.version.to_string());
            digest_input.push(':');
            digest_input.push_str(&saved.sha256);
            digest_input.push('\n');
        }
    }
    let dig = if digest_input.is_empty() {
        String::new()
    } else {
        safety::sha256_hex(digest_input.as_bytes())
    };
    Ok((ver_sum, dig))
}

impl Workflows {
    fn daemon_private_values(&self) -> Vec<String> {
        self.blocks_v1_private_values
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn read_live_work_snapshot(
        &self,
        conn: &Connection,
        run_id: &str,
        reads: &[String],
    ) -> Result<Option<(u32, String)>> {
        let reader = self
            .blocks_v1_live_work
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(f) = reader {
            return Ok(f(run_id, reads));
        }
        // Without a live workspace reader, if the card covers any work (`!reads.is_empty()`),
        // return `None` (fail closed so unknown outside file changes take `yes` away).
        if !reads.is_empty() {
            return Ok(None);
        }
        Ok(Some(compute_sqlite_reads_snapshot(conn, run_id, reads)?))
    }

    /// Daemon-side helper: opens and persists an authoritative `blocks.v1` card in
    /// `blocks_v1_open_cards` with the current shown work version/digest, open points, and
    /// pre-answer driver state snapshot.
    pub fn blocks_v1_open_card(&self, spec: OpenCardSpec) -> Result<String> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            let live_open_points: Vec<StoredOpenPointSnapshot> =
                open_points::list_points(conn, &spec.run_id)?
                    .into_iter()
                    .filter(|pt| pt.is_open())
                    .map(|pt| StoredOpenPointSnapshot {
                        point_id: pt.point_id,
                        kind: open_points::kind_as_str(pt.kind).to_owned(),
                        version: pt.subject_version,
                    })
                    .collect();
            let (shown_version, shown_digest) = self
                .read_live_work_snapshot(conn, &spec.run_id, &spec.reads)?
                .unwrap_or_else(|| {
                    compute_sqlite_reads_snapshot(conn, &spec.run_id, &spec.reads)
                        .unwrap_or((0, String::new()))
                });
            let prev_state_json = driver::load_driver_state(conn, &spec.run_id)?
                .map(|st| serde_json::to_string(&st))
                .transpose()
                .map_err(|e| WorkflowError::invalid(format!("serialize driver state: {e}")))?;
            let reads_json = serde_json::to_string(&spec.reads)
                .map_err(|e| WorkflowError::invalid(format!("serialize reads: {e}")))?;
            let pts_json = serde_json::to_string(&live_open_points)
                .map_err(|e| WorkflowError::invalid(format!("serialize open points: {e}")))?;
            let buttons_json = serde_json::to_string(&spec.buttons)
                .map_err(|e| WorkflowError::invalid(format!("serialize buttons: {e}")))?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO blocks_v1_open_cards (
                    card_id, run_id, card_kind, question_id, step_id, reads_json,
                    shown_version, shown_digest, shown_open_points_json, work_showable,
                    buttons_json, previous_driver_state_json, settled_point_ids_json,
                    answered, answered_choice, answered_at, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, 0, NULL, NULL, ?13)",
                params![
                    spec.card_id,
                    spec.run_id,
                    spec.card_kind,
                    spec.question_id,
                    spec.step_id,
                    reads_json,
                    i64::from(shown_version),
                    shown_digest,
                    pts_json,
                    i64::from(spec.work_showable),
                    buttons_json,
                    prev_state_json,
                    now,
                ],
            )?;
            tx.commit()?;
            Ok(spec.card_id)
        })
    }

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

    /// `blocks_v1.stop`: persists the Stop button (`SendEnd`) atomically under the per-run lock.
    /// Never accepts a caller-supplied report body.
    pub fn blocks_v1_stop(&self, raw: Value) -> Result<Value> {
        let p: StopParams = serde_json::from_value(raw)
            .map_err(|e| WorkflowError::invalid(format!("invalid blocks_v1.stop params: {e}")))?;
        let now = now_iso();
        let st = self.with_conn_mut(|conn| one_move::record_person_stop(conn, &p.run_id, &now))?;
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

    /// `blocks_v1.message`: records a person's message beside a run using the daemon's own
    /// private-values list (never supplied by the window).
    pub fn blocks_v1_message(&self, raw: Value) -> Result<Value> {
        let p: MessageParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.message params: {e}"))
        })?;
        let now = now_iso();
        let privs = self.daemon_private_values();
        let cleaned = safety::scan_and_clean(&p.text, &privs)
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
                conn, &p.run_id, &p.wish_id, &cleaned, None, false, &privs, &now,
            )?;
            Ok(json!({
                "run_id": p.run_id,
                "wish_id": p.wish_id,
                "held_during_report": false,
            }))
        })
    }

    /// `blocks_v1.answer`: handles a button click on a daemon-owned open card.
    /// Accepts ONLY `{ card_id, button_id, tick_checked, words }` from the window.
    pub fn blocks_v1_answer(&self, raw: Value) -> Result<Value> {
        let p: AnswerParams = serde_json::from_value(raw)
            .map_err(|e| WorkflowError::invalid(format!("invalid blocks_v1.answer params: {e}")))?;
        let now = now_iso();
        let privs = self.daemon_private_values();

        self.with_conn_mut(|conn| {
            let Some(saved_card) = load_open_card(conn, &p.card_id)? else {
                return Ok(json!({
                    "card_id": p.card_id,
                    "status": "unknown_card",
                    "message": "This card is no longer open.",
                }));
            };
            if saved_card.answered {
                return Ok(json!({
                    "run_id": saved_card.run_id,
                    "card_id": saved_card.card_id,
                    "status": "already_answered",
                    "message": "This card was already answered.",
                }));
            }
            // Verify run exists and is open, and has NOT been stopped by the person.
            let local_state = restart_recovery::get_local_run_state(conn, &saved_card.run_id)?;
            let move_state = one_move::load_state(conn, &saved_card.run_id)?;
            if local_state != Some(LocalRunState::Open)
                || move_state.stopped_by_person
                || move_state.late_no_stop_pressed
            {
                return Ok(json!({
                    "run_id": saved_card.run_id,
                    "card_id": saved_card.card_id,
                    "status": "run_not_open",
                    "message": "This run is no longer open.",
                }));
            }

            // 1. Non-flow app cards: dispatch strictly through `resolve_app_card_action`.
            if saved_card.card_kind != "flow_question" {
                let Some(action) = resolve_app_card_action(&saved_card.card_kind, &p.button_id)
                else {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "status": "unknown_button",
                        "message": "That button is not valid for this card.",
                    }));
                };
                match action {
                    AppCardAction::EndTheRun => {
                        let _ = one_move::record_person_stop(conn, &saved_card.run_id, &now)?;
                    }
                    AppCardAction::LateNoStopIt => {
                        // Daemon builds the `stopped` report itself from persisted driver state.
                        let drv_st = driver::load_driver_state(conn, &saved_card.run_id)?;
                        let stopped_report = json!({
                            "run_id": saved_card.run_id,
                            "block": drv_st.as_ref().map(|s| s.block_id.as_str()).unwrap_or(""),
                            "number": drv_st.as_ref().map(|s| s.block_number).unwrap_or(1),
                            "result": "stopped",
                            "state": {},
                        })
                        .to_string();
                        let _ = one_move::record_late_no_stop_it(
                            conn,
                            &saved_card.run_id,
                            &stopped_report,
                            &now,
                        )?;
                    }
                    AppCardAction::LateNoLetItFinish => {
                        let _ =
                            one_move::record_late_no_let_it_finish(conn, &saved_card.run_id, &now)?;
                    }
                    AppCardAction::TakeItAsItIs => {
                        let open_ids: Vec<String> = open_points::list_points(conn, &saved_card.run_id)?
                            .into_iter()
                            .filter(|pt| pt.is_open() && pt.showable)
                            .map(|pt| pt.point_id)
                            .collect();
                        if !open_ids.is_empty() {
                            open_points::settle_points(conn, &saved_card.run_id, &open_ids, true)?;
                        }
                    }
                    AppCardAction::LookAgain
                    | AppCardAction::TryAgain
                    | AppCardAction::ChooseAnotherAi
                    | AppCardAction::UseSameModelFresh
                    | AppCardAction::LetSameAiCheck
                    | AppCardAction::WaitForAi
                    | AppCardAction::GoOnWithoutIt
                    | AppCardAction::WorkOnItAgain => {}
                }
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute(
                    "UPDATE blocks_v1_open_cards
                     SET answered = 1, answered_choice = ?2, answered_at = ?3
                     WHERE card_id = ?1",
                    params![saved_card.card_id, p.button_id, now],
                )?;
                tx.commit()?;
                return Ok(json!({
                    "run_id": saved_card.run_id,
                    "card_id": saved_card.card_id,
                    "status": "action_applied",
                    "action": action.as_str(),
                    "message": format!("Action `{}` recorded.", action.as_str()),
                }));
            }

            // 2. Flow question card: button meaning comes strictly from the daemon's saved card.
            let Some(btn) = saved_card.buttons.iter().find(|b| b.id == p.button_id) else {
                return Ok(json!({
                    "run_id": saved_card.run_id,
                    "card_id": saved_card.card_id,
                    "status": "unknown_button",
                    "message": "That choice is not offered on this card.",
                }));
            };
            let trimmed_words = p.words.as_deref().map(str::trim).filter(|w| !w.is_empty());
            if btn.takes_words == "must_be_filled" && trimmed_words.is_none() {
                return Ok(json!({
                    "run_id": saved_card.run_id,
                    "card_id": saved_card.card_id,
                    "status": "words_required",
                    "message": "Please write your direction before choosing this option.",
                }));
            }

            // Fail closed if `yes` or checked tick on unshowable work.
            if (btn.is_yes || p.tick_checked) && !saved_card.work_showable {
                return Ok(json!({
                    "run_id": saved_card.run_id,
                    "card_id": saved_card.card_id,
                    "question_id": saved_card.question_id,
                    "status": "refused_unshowable",
                    "message": "This work cannot be shown and cannot be accepted.",
                }));
            }

            // Read LIVE work snapshot and LIVE open points at THIS exact moment (never from window).
            let live_open_points: Vec<OpenPointSnapshot> =
                open_points::list_points(conn, &saved_card.run_id)?
                    .into_iter()
                    .filter(|pt| pt.is_open())
                    .map(|pt| OpenPointSnapshot {
                        point_id: pt.point_id,
                        kind: pt.kind,
                        version: pt.subject_version,
                    })
                    .collect();
            let live_snap_opt =
                self.read_live_work_snapshot(conn, &saved_card.run_id, &saved_card.reads)?;
            let (live_ver, live_dig) = match live_snap_opt {
                Some((v, d)) => (v, d),
                None if btn.is_yes || p.tick_checked => {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "question_id": saved_card.question_id,
                        "status": "void_reask",
                        "message": "The current work could not be verified; please review the card again.",
                    }));
                }
                None => (saved_card.shown_version, saved_card.shown_digest.clone()),
            };

            let card = ShownCard {
                run_id: saved_card.run_id.clone(),
                question_id: saved_card.question_id.clone(),
                step_id: saved_card.step_id.clone(),
                shown_version: saved_card.shown_version,
                shown_digest: saved_card.shown_digest.clone(),
                work_showable: saved_card.work_showable,
                open_points: saved_card.shown_open_points.clone(),
                is_points_card: false,
                tick_default: false,
            };
            let live = LiveWorkSnapshot {
                version: live_ver,
                digest: live_dig,
                open_points: live_open_points,
            };
            let ans = CardAnswer {
                question_id: saved_card.question_id.clone(),
                choice: btn.id.clone(),
                is_yes: btn.is_yes,
                tick_checked: p.tick_checked,
                words: trimmed_words.map(str::to_owned),
                answered_by: Answerer::Person,
                opens_new_point: false,
            };
            let outcome = approvals::validate_and_record_answer(
                conn,
                &card,
                &ans,
                &live,
                &btn.next_step,
                &now,
            )?;
            let content_changed_before_handling = matches!(outcome, AnswerOutcome::VoidReask { .. });
            if let Some(raw_w) = trimmed_words {
                if matches!(
                    outcome,
                    AnswerOutcome::Accepted { .. } | AnswerOutcome::VoidReask { .. }
                ) {
                    let req = match btn.takes_words.as_str() {
                        "must_be_filled" => WordsRequirement::MustBeFilled,
                        "may_stay_empty" => WordsRequirement::MayStayEmpty,
                        _ => WordsRequirement::None,
                    };
                    let _ = choice_with_words::handle_choice_with_words(
                        conn,
                        &saved_card.run_id,
                        &format!("w:{}:{}", saved_card.question_id, uuid::Uuid::new_v4()),
                        &saved_card.question_id,
                        &btn.id,
                        btn.is_no,
                        req,
                        Some(raw_w),
                        Answerer::Person,
                        content_changed_before_handling,
                        &privs,
                        &now,
                    )?;
                }
            }

            if let AnswerOutcome::Accepted { .. } = &outcome {
                let settled_ids: Vec<String> = if p.tick_checked {
                    saved_card
                        .shown_open_points
                        .iter()
                        .map(|pt| pt.point_id.clone())
                        .collect()
                } else {
                    Vec::new()
                };
                let settled_json = serde_json::to_string(&settled_ids)
                    .map_err(|e| WorkflowError::invalid(format!("serialize settled points: {e}")))?;
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute(
                    "UPDATE blocks_v1_open_cards
                     SET answered = 1, answered_choice = ?2, settled_point_ids_json = ?3, answered_at = ?4
                     WHERE card_id = ?1",
                    params![saved_card.card_id, btn.id, settled_json, now],
                )?;
                if let Some(mut drv_st) = driver::load_driver_state(&tx, &saved_card.run_id)? {
                    drv_st.last_chosen_option = Some(btn.id.clone());
                    if let Some(top) = drv_st.frames.last_mut() {
                        top.stage_id = btn.next_step.clone();
                    }
                    driver::save_driver_state_in_tx(&tx, &drv_st, &now)?;
                }
                tx.commit()?;
            }

            let (status, message) = match &outcome {
                AnswerOutcome::Accepted { .. } => ("accepted", "Answer recorded."),
                AnswerOutcome::VoidReask { .. } => (
                    "void_reask",
                    "The work or open points changed while this card was open; please review again.",
                ),
                AnswerOutcome::RefusedUnshowable => (
                    "refused_unshowable",
                    "This work cannot be shown and cannot be accepted.",
                ),
                AnswerOutcome::RefusedNeedsPerson { .. } => (
                    "refused_needs_person",
                    "This choice requires the person to answer.",
                ),
            };
            Ok(json!({
                "run_id": saved_card.run_id,
                "card_id": saved_card.card_id,
                "question_id": saved_card.question_id,
                "status": status,
                "message": message,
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

    /// `blocks_v1.report`: builds the local end-report payload for `run_id`.
    /// Never reports an unknown run as `"open"`.
    pub fn blocks_v1_report(&self, raw: Value) -> Result<Value> {
        let p: ReportParams = serde_json::from_value(raw)
            .map_err(|e| WorkflowError::invalid(format!("invalid blocks_v1.report params: {e}")))?;
        self.read(|conn| {
            let Some(local_state) = restart_recovery::get_local_run_state(conn, &p.run_id)? else {
                return Err(WorkflowError::invalid(format!(
                    "unknown blocks.v1 run `{}`",
                    p.run_id
                )));
            };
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

    /// `blocks_v1.late_no`: applies late-No semantics against the daemon's own record of the MOST
    /// RECENT answered question for `run_id` (never trusting a card id from the window).
    /// - If `BegunState::NotBegun`: deletes the last answer (regardless of `is_yes`), records a
    ///   durable `no` refusal, reopens any points settled by that answer, restores the saved
    ///   pre-answer driver state (counters, fields, cursor), and reopens the card.
    /// - Otherwise (`AiStartWritten` / `ReportMayHaveGoneOut`): holds via `late_no_hold` and opens
    ///   an authoritative `late_no` card (`"Stop it"` / `"Let it finish"`).
    pub fn blocks_v1_late_no(&self, raw: Value) -> Result<Value> {
        let p: LateNoParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.late_no params: {e}"))
        })?;
        let now = now_iso();
        let last_card = self.read(|conn| load_last_answered_flow_card(conn, &p.run_id))?;
        let last_qid = last_card.as_ref().map(|c| c.question_id.clone());

        let outcome = self.with_conn_mut(|conn| {
            one_move::apply_late_no(conn, &p.run_id, last_qid.as_deref(), &now)
        })?;
        match outcome {
            LateNoOutcome::RevertedToQuestionWithNo => {
                if let Some(card) = last_card {
                    self.with_conn_mut(|conn| {
                        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                        refusals::record_no_to_text(
                            &tx,
                            &p.run_id,
                            &card.question_id,
                            &card.shown_digest,
                            &now,
                        )?;
                        if let Some(settled_raw) = card.settled_point_ids_json.as_deref() {
                            let ids: Vec<String> =
                                serde_json::from_str(settled_raw).unwrap_or_default();
                            for pid in ids {
                                tx.execute(
                                    "UPDATE blocks_v1_open_points
                                     SET settled_for_version = NULL, settled_for_good = 0
                                     WHERE run_id = ?1 AND point_id = ?2",
                                    params![p.run_id, pid],
                                )?;
                            }
                        }
                        if let Some(prev_raw) = card.previous_driver_state_json.as_deref() {
                            if let Ok(prev_st) = serde_json::from_str::<PersistedDriverState>(prev_raw)
                            {
                                driver::save_driver_state_in_tx(&tx, &prev_st, &now)?;
                            }
                        }
                        tx.execute(
                            "UPDATE blocks_v1_open_cards
                             SET answered = 0, answered_choice = NULL, settled_point_ids_json = NULL, answered_at = NULL
                             WHERE card_id = ?1",
                            params![card.card_id],
                        )?;
                        tx.commit()?;
                        Ok(())
                    })?;
                    return Ok(json!({
                        "run_id": p.run_id,
                        "reopened_card_id": card.card_id,
                        "outcome": "reverted_to_question_with_no",
                    }));
                }
                Ok(json!({
                    "run_id": p.run_id,
                    "outcome": "reverted_to_question_with_no",
                }))
            }
            LateNoOutcome::HeldForPersonDecision { what_begun } => {
                let late_card_id = format!("late-no:{}:{}", p.run_id, uuid::Uuid::new_v4());
                let report_may_be_out =
                    matches!(what_begun, BegunState::ReportMayHaveGoneOut { .. });
                let _ = self.blocks_v1_open_card(OpenCardSpec {
                    card_id: late_card_id.clone(),
                    run_id: p.run_id.clone(),
                    card_kind: "late_no".to_owned(),
                    question_id: "late_no".to_owned(),
                    step_id: "late_no".to_owned(),
                    reads: Vec::new(),
                    work_showable: true,
                    buttons: Vec::new(),
                })?;
                Ok(json!({
                    "run_id": p.run_id,
                    "card_id": late_card_id,
                    "report_may_be_out": report_may_be_out,
                    "outcome": "held_for_person_decision",
                }))
            }
        }
    }

    /// `blocks_v1.check_text`: fetches the exact cleaned check text saved for `(run_id, step_id,
    /// version)` so end-report "who checked" links display the real check text for that version.
    pub fn blocks_v1_check_text(&self, raw: Value) -> Result<Value> {
        let p: CheckTextParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.check_text params: {e}"))
        })?;
        self.read(|conn| {
            let row: Option<(String, bool)> = OptionalExtension::optional(conn.query_row(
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
