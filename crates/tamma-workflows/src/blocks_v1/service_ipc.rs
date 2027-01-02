//! Daemon IPC service methods on [`Workflows`] for `blocks.v1`:
//! `blocks_v1.status`, `blocks_v1.start`, `blocks_v1.answer`, `blocks_v1.message`,
//! `blocks_v1.stop`, `blocks_v1.list`, `blocks_v1.report`, `blocks_v1.late_no`, and
//! `blocks_v1.check_text`.
//!
//! Security & authority invariant:
//! - The daemon creates and persists every open card in `blocks_v1_open_cards` (superseding any
//!   prior unanswered card for the same run so at most one card is open per run).
//! - The window sends ONLY `{ card_id, button_id, tick_checked, words }` on `blocks_v1.answer`,
//!   `{ run_id, text }` on `blocks_v1.message`, and `{ run_id }` on `blocks_v1.stop` /
//!   `blocks_v1.late_no` (all with `#[serde(deny_unknown_fields)]`).
//! - Everything else (live work version/digest — including real on-disk file hashing — live open
//!   points, button meaning, `offers_tick`, private values, open-run/stopped/`late_no_hold` state,
//!   and complete `stopped` report construction) is owned and read by the daemon itself.
//! - Every answer commit (answer row, open-point tick settlement, pending words, card answered,
//!   and driver state) and every late-No reversal commits atomically in ONE `IMMEDIATE`
//!   transaction under the per-run lock.
//! - While `SUPPORTED_BLOCKS_V1_PIECE == 0`, `blocks_v1_start` always refuses with
//!   [`UNSUPPORTED_MESSAGE`].

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Result, WorkflowError};
use crate::service::Workflows;

use super::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, OpenPointKind, OpenPointSnapshot,
    ShownCard,
};
use super::choice_with_words;
use super::driver::{
    self, BlockDriver, DriverFrame, DriverOutcome, PersistedDriverState, ServerBlock,
};
use super::one_move::{self, global_run_locks, BegunState, OutboundAction};
use super::open_points;
use super::open_wish;
use super::orchestrator_boundary::{self, PersonCardKind};
use super::pre_start::{self, PreStartDecision, StartCardButton};
use super::refusals;
use super::restart_recovery::{self, LocalRunState, RestartDecision};
use super::safety;
use super::step_progress;
use super::who_checks;
use super::{FORM_NAME, FORM_VERSION, SUPPORTED_BLOCKS_V1_PIECE, UNSUPPORTED_MESSAGE};

const fn is_piece_enabled(piece: u32) -> bool {
    piece >= 1
}

fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "2026-01-01T00:00:00Z".to_owned())
}

/// Ensures `blocks_v1_open_cards` and `blocks_v1_card_actions` exist so every card and every
/// app-card button action is backed by an authoritative durable daemon record.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_open_cards (
            card_id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            card_kind TEXT NOT NULL,
            question_id TEXT NOT NULL,
            step_id TEXT NOT NULL,
            computer TEXT NOT NULL DEFAULT '',
            flow TEXT NOT NULL DEFAULT '',
            version TEXT NOT NULL DEFAULT '',
            reads_json TEXT NOT NULL,
            tracked_files_json TEXT NOT NULL DEFAULT '[]',
            shown_version INTEGER NOT NULL,
            shown_digest TEXT NOT NULL,
            shown_open_points_json TEXT NOT NULL,
            work_showable INTEGER NOT NULL,
            offers_tick INTEGER NOT NULL DEFAULT 0,
            buttons_json TEXT NOT NULL,
            block_json TEXT,
            card_display_json TEXT NOT NULL DEFAULT '{}',
            previous_driver_state_json TEXT,
            settled_point_ids_json TEXT,
            answered INTEGER NOT NULL DEFAULT 0,
            answered_choice TEXT,
            answered_is_no INTEGER NOT NULL DEFAULT 0,
            answered_by TEXT,
            answered_words TEXT,
            late_no_needs_words INTEGER NOT NULL DEFAULT 0,
            answered_at TEXT,
            created_at TEXT NOT NULL,
            block_number INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_blocks_v1_open_cards_run
            ON blocks_v1_open_cards (run_id, answered, answered_at);
        CREATE TABLE IF NOT EXISTS blocks_v1_card_actions (
            action_id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            card_id TEXT NOT NULL,
            card_kind TEXT NOT NULL,
            action TEXT NOT NULL,
            consumed INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_deleted_files (
            run_id TEXT NOT NULL,
            file_path TEXT NOT NULL,
            step_id TEXT NOT NULL,
            deleted_at TEXT NOT NULL,
            PRIMARY KEY (run_id, file_path)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_file_baselines (
            run_id TEXT NOT NULL,
            file_path TEXT NOT NULL,
            existed INTEGER NOT NULL,
            baseline_text TEXT,
            raw_sha256 TEXT,
            unshowable INTEGER NOT NULL DEFAULT 0,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, file_path)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_baseline_seals (
            run_id TEXT PRIMARY KEY,
            folder_scanned INTEGER NOT NULL DEFAULT 0,
            sealed_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_run_expectations (
            run_id TEXT PRIMARY KEY,
            computer TEXT NOT NULL,
            flow TEXT NOT NULL,
            version TEXT NOT NULL,
            current_block_json TEXT,
            reported_block_routes_json TEXT,
            run_inputs_json TEXT NOT NULL DEFAULT '{}',
            reported_state_json TEXT NOT NULL DEFAULT '{}',
            exhausted_outer_counters_json TEXT NOT NULL DEFAULT '[]',
            last_server_fingerprint TEXT,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_run_local_meta (
            run_id TEXT PRIMARY KEY,
            project_id TEXT,
            run_folder TEXT,
            account_id TEXT,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_waiting_reasons (
            run_id TEXT PRIMARY KEY,
            reason TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_held_ai_results (
            run_id TEXT PRIMARY KEY,
            start_id TEXT NOT NULL,
            canonical_step TEXT NOT NULL,
            prepared_json TEXT NOT NULL,
            reply_json TEXT NOT NULL,
            chosen_opt TEXT,
            author_record_json TEXT,
            existing_before_json TEXT NOT NULL,
            saved_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_step_excluded_ais (
            run_id TEXT NOT NULL,
            canonical_step TEXT NOT NULL,
            account_id TEXT NOT NULL,
            model TEXT NOT NULL,
            excluded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, canonical_step, account_id, model)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_end_reports (
            run_id TEXT PRIMARY KEY,
            outcome TEXT NOT NULL,
            detail TEXT,
            seen_at TEXT,
            updated_at TEXT NOT NULL
        );",
    )?;
    // Upgrade older databases that created `blocks_v1_open_cards` before PR 9c.
    let mut existing_cols = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_open_cards)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            existing_cols.insert(col?);
        }
    }
    for (col, ddl) in [
        ("block_json", "ALTER TABLE blocks_v1_open_cards ADD COLUMN block_json TEXT"),
        (
            "card_display_json",
            "ALTER TABLE blocks_v1_open_cards ADD COLUMN card_display_json TEXT NOT NULL DEFAULT '{}'",
        ),
        ("answered_by", "ALTER TABLE blocks_v1_open_cards ADD COLUMN answered_by TEXT"),
        (
            "late_no_needs_words",
            "ALTER TABLE blocks_v1_open_cards ADD COLUMN late_no_needs_words INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "block_number",
            "ALTER TABLE blocks_v1_open_cards ADD COLUMN block_number INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !existing_cols.contains(col) {
            conn.execute(ddl, [])?;
        }
    }
    // Upgrade older databases that created `blocks_v1_file_baselines` before V1/V2/V3.
    let mut base_cols = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_file_baselines)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            base_cols.insert(col?);
        }
    }
    for (col, ddl) in [
        (
            "raw_sha256",
            "ALTER TABLE blocks_v1_file_baselines ADD COLUMN raw_sha256 TEXT",
        ),
        (
            "unshowable",
            "ALTER TABLE blocks_v1_file_baselines ADD COLUMN unshowable INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !base_cols.contains(col) {
            conn.execute(ddl, [])?;
        }
    }
    let mut meta_cols = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_run_local_meta)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            meta_cols.insert(col?);
        }
    }
    if !meta_cols.contains("account_id") {
        conn.execute(
            "ALTER TABLE blocks_v1_run_local_meta ADD COLUMN account_id TEXT",
            [],
        )?;
    }
    Ok(())
}

/// Durable app-card directive queued in `blocks_v1_card_actions` for the driver/host loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCardAction {
    pub action_id: String,
    pub run_id: String,
    pub card_id: String,
    pub card_kind: String,
    pub action: String,
    pub created_at: String,
}

/// Authoritative button definition saved with an open flow-question card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCardButton {
    pub id: String,
    pub is_yes: bool,
    pub is_no: bool,
    /// True iff this option is named by the `ask` stage's `"handover"` field (S10: never guessed
    /// from an option literally named `"handover"`).
    #[serde(default)]
    pub is_handover: bool,
    /// `"none"`, `"may_stay_empty"`, or `"must_be_filled"`.
    pub takes_words: String,
    pub next_step: String,
    /// App's own word derived from the route ("Yes", "No", "Goes on", "Work on it again",
    /// "End the run", "No, end the run", "No, work on it again").
    #[serde(default)]
    pub app_word: String,
    /// Cleaned display label with the app's own word before the flow's words (CONTRACT line 169).
    #[serde(default)]
    pub label: String,
}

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
    pub computer: String,
    pub flow: String,
    pub version: String,
    pub reads: Vec<String>,
    /// Real filesystem paths covered by this card; hashed from disk at display AND answer time.
    pub tracked_files: Vec<String>,
    pub work_showable: bool,
    pub offers_tick: bool,
    pub buttons: Vec<SavedCardButton>,
    /// Serialized `ServerBlock` so `blocks_v1.answer` runs the exact same `compute_transition`
    /// as `BlockDriver` (counters, resets, limits with `else`, state fields, and block endings).
    pub block_json: Option<String>,
    /// Cleaned display payload saved from the same read as `shown_version` / `shown_digest` so
    /// `blocks_v1.open_card` restores the exact card across window reloads.
    pub card_display_json: Option<String>,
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
    ICheckMyself,
    AlwaysInProject,
    WaitForAi,
    GoOnWithoutIt,
    GiveDirection,
    TakePart,
    GoOn,
    AllowOneStart,
    RefuseStart,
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
            Self::ICheckMyself => "i_check_myself",
            Self::AlwaysInProject => "always_in_project",
            Self::WaitForAi => "wait",
            Self::GoOnWithoutIt => "go_on_without_it",
            Self::GiveDirection => "give_direction",
            Self::TakePart => "take_part",
            Self::GoOn => "go_on",
            Self::AllowOneStart => "yes",
            Self::RefuseStart => "no",
            Self::TakeItAsItIs => "take_it_as_is",
            Self::WorkOnItAgain => "work_on_it_again",
        }
    }
}

/// Single canonical `(card_kind, button_id) -> AppCardAction` lookup table.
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
        ("run_refused", "try_again") => Some(AppCardAction::TryAgain),
        ("run_refused", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("broken_form_ended", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("waiting_for_provider", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
        ("waiting_for_provider", "wait") => Some(AppCardAction::WaitForAi),
        ("waiting_for_provider", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("before_ai_start", "yes") => Some(AppCardAction::AllowOneStart),
        ("before_ai_start", "no") => Some(AppCardAction::RefuseStart),
        ("before_ai_start", "always_in_project") => Some(AppCardAction::AlwaysInProject),
        ("before_ai_start", "try_again") => Some(AppCardAction::TryAgain),
        ("before_ai_start", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
        ("before_ai_start", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("who_checks", "same_model_fresh") => Some(AppCardAction::UseSameModelFresh),
        ("who_checks", "let_same_ai_check") => Some(AppCardAction::LetSameAiCheck),
        ("who_checks", "i_check_myself") => Some(AppCardAction::ICheckMyself),
        ("who_checks", "always_in_project") => Some(AppCardAction::AlwaysInProject),
        ("who_checks", "wait") => Some(AppCardAction::WaitForAi),
        ("who_checks", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("unreadable_message", "try_again") => Some(AppCardAction::TryAgain),
        ("unreadable_message", "go_on_without_it") => Some(AppCardAction::GoOnWithoutIt),
        ("unreadable_message", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("failed_step", "try_again") => Some(AppCardAction::TryAgain),
        ("failed_step", "give_direction") => Some(AppCardAction::GiveDirection),
        ("failed_step", "take_part") => Some(AppCardAction::TakePart),
        ("failed_step", "go_on_without_it") => Some(AppCardAction::GoOnWithoutIt),
        ("failed_step", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("points_card", "take_it_as_is") => Some(AppCardAction::TakeItAsItIs),
        ("points_card", "work_on_it_again") => Some(AppCardAction::WorkOnItAgain),
        ("points_card", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("late_no", "stop_it") => Some(AppCardAction::LateNoStopIt),
        ("late_no", "let_it_finish") => Some(AppCardAction::LateNoLetItFinish),
        ("circle_limit", "go_on") => Some(AppCardAction::GoOn),
        ("circle_limit", "end_the_run") => Some(AppCardAction::EndTheRun),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenCardReadParams {
    run_id: String,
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
    computer: String,
    flow: String,
    version: String,
    reads: Vec<String>,
    tracked_files: Vec<String>,
    shown_version: u32,
    shown_digest: String,
    shown_open_points: Vec<OpenPointSnapshot>,
    work_showable: bool,
    offers_tick: bool,
    buttons: Vec<SavedCardButton>,
    block_json: Option<String>,
    card_display_json: String,
    previous_driver_state_json: Option<String>,
    settled_point_ids_json: Option<String>,
    answered: bool,
    answered_choice: Option<String>,
    answered_is_no: bool,
    answered_words: Option<String>,
    late_no_needs_words: bool,
    answered_at: Option<String>,
    block_number: u64,
}

fn load_open_card(conn: &Connection, card_id: &str) -> Result<Option<SavedOpenCardRow>> {
    let mut stmt = conn.prepare(
        "SELECT card_id, run_id, card_kind, question_id, step_id,
                computer, flow, version, reads_json, tracked_files_json,
                shown_version, shown_digest, shown_open_points_json, work_showable,
                offers_tick, buttons_json, block_json, card_display_json,
                previous_driver_state_json, settled_point_ids_json,
                answered, answered_choice, answered_is_no, answered_words, late_no_needs_words,
                answered_at, block_number
         FROM blocks_v1_open_cards
         WHERE card_id = ?1",
    )?;
    let row = stmt
        .query_row(params![card_id], |r| {
            let reads_json: String = r.get(8)?;
            let files_json: String = r.get(9)?;
            let shown_ver: i64 = r.get(10)?;
            let pts_json: String = r.get(12)?;
            let buttons_json: String = r.get(15)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                reads_json,
                files_json,
                shown_ver,
                r.get::<_, String>(11)?,
                pts_json,
                r.get::<_, i64>(13)? != 0,
                r.get::<_, i64>(14)? != 0,
                buttons_json,
                r.get::<_, Option<String>>(16)?,
                r.get::<_, String>(17)?,
                r.get::<_, Option<String>>(18)?,
                r.get::<_, Option<String>>(19)?,
                r.get::<_, i64>(20)? != 0,
                r.get::<_, Option<String>>(21)?,
                r.get::<_, i64>(22)? != 0,
                r.get::<_, Option<String>>(23)?,
                r.get::<_, i64>(24)? != 0,
                r.get::<_, Option<String>>(25)?,
                r.get::<_, i64>(26)?,
            ))
        })
        .optional()?;
    let Some((
        card_id,
        run_id,
        card_kind,
        question_id,
        step_id,
        computer,
        flow,
        version,
        reads_json,
        files_json,
        shown_ver,
        shown_digest,
        pts_json,
        work_showable,
        offers_tick,
        buttons_json,
        block_json,
        card_display_json,
        previous_driver_state_json,
        settled_point_ids_json,
        answered,
        answered_choice,
        answered_is_no,
        answered_words,
        late_no_needs_words,
        answered_at,
        block_number_raw,
    )) = row
    else {
        return Ok(None);
    };
    let reads: Vec<String> = serde_json::from_str(&reads_json)
        .map_err(|e| WorkflowError::invalid(format!("corrupt card reads: {e}")))?;
    let tracked_files: Vec<String> = serde_json::from_str(&files_json)
        .map_err(|e| WorkflowError::invalid(format!("corrupt card tracked_files: {e}")))?;
    let stored_pts: Vec<StoredOpenPointSnapshot> = serde_json::from_str(&pts_json)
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
        computer,
        flow,
        version,
        reads,
        tracked_files,
        shown_version: u32::try_from(shown_ver).unwrap_or(0),
        shown_digest,
        shown_open_points,
        work_showable,
        offers_tick,
        buttons,
        block_json,
        card_display_json,
        previous_driver_state_json,
        settled_point_ids_json,
        answered,
        answered_choice,
        answered_is_no,
        answered_words,
        late_no_needs_words,
        answered_at,
        block_number: u64::try_from(block_number_raw).unwrap_or(0),
    }))
}

/// Loads the TRUE MOST RECENT answered flow question card for `run_id` (CONTRACT line 92:
/// never skips a `no` or `handover` to take back an older answer).
fn load_last_answered_flow_card(
    conn: &Connection,
    run_id: &str,
) -> Result<Option<SavedOpenCardRow>> {
    let cid: Option<String> = conn
        .query_row(
            "SELECT card_id
             FROM blocks_v1_open_cards
             WHERE run_id = ?1
               AND card_kind = 'flow_question'
               AND answered = 1
               AND answered_choice NOT IN ('__superseded__', '__void_reask__')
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

/// Records that a step of `run_id` explicitly deleted `file_path` (T2: a missing file counts as
/// `"deleted"` ONLY when its parent folder still exists AND this table records that the run
/// deleted it; otherwise a missing file makes the work unshowable and strips `yes`).
pub fn record_run_deleted_file_in_tx(
    tx: &Connection,
    run_id: &str,
    step_id: &str,
    file_path: &str,
    now: &str,
) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO blocks_v1_deleted_files (
            run_id, file_path, step_id, deleted_at
        ) VALUES (?1, ?2, ?3, ?4)",
        params![run_id, file_path, step_id, now],
    )?;
    Ok(())
}

/// Records that a step of `run_id` explicitly deleted `file_path` under the per-run lock.
pub fn record_run_deleted_file(
    conn: &mut Connection,
    run_id: &str,
    step_id: &str,
    file_path: &str,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_run_deleted_file_in_tx(&tx, run_id, step_id, file_path, now)?;
        tx.commit()?;
        Ok(())
    })
}

/// Returns `true` iff `blocks_v1_deleted_files` records that a step of `run_id` deleted `file_path`.
pub fn is_file_recorded_deleted_by_run(
    conn: &Connection,
    run_id: &str,
    file_path: &str,
) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM blocks_v1_deleted_files WHERE run_id = ?1 AND file_path = ?2",
            params![run_id, file_path],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Records the pre-run baseline state of `file_path` for `run_id` ONCE (`INSERT OR IGNORE`, never
/// overwriting an earlier pre-run baseline), saving its raw SHA-256 fingerprint and scrubbing
/// `baseline_text` with `private_values` before persisting (T5, V1, V2, V3).
///
/// V2: if `baseline_text` cannot be cleaned (e.g. NUL byte or malformed PEM header), records
/// `unshowable = 1, baseline_text = NULL` instead of returning an error that would halt the run.
#[allow(clippy::too_many_arguments)]
pub fn record_file_baseline_with_hash_in_tx(
    tx: &Connection,
    run_id: &str,
    file_path: &str,
    existed: bool,
    raw_sha256: Option<&str>,
    baseline_text: Option<&str>,
    private_values: &[String],
    now: &str,
) -> Result<()> {
    let (cleaned_baseline, unshowable) = match baseline_text {
        Some(raw) => match safety::scan_and_clean(raw, private_values) {
            Ok(c) => (Some(c.text), false),
            Err(_) => (None, true),
        },
        None => (None, existed && raw_sha256.is_some()),
    };
    tx.execute(
        "INSERT OR IGNORE INTO blocks_v1_file_baselines (
            run_id, file_path, existed, baseline_text, raw_sha256, unshowable, recorded_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            run_id,
            file_path,
            i64::from(existed),
            cleaned_baseline,
            raw_sha256,
            i64::from(unshowable),
            now,
        ],
    )?;
    Ok(())
}

/// Records the pre-run baseline state of `file_path` for `run_id` ONCE (`INSERT OR IGNORE`).
pub fn record_file_baseline_in_tx(
    tx: &Connection,
    run_id: &str,
    file_path: &str,
    existed: bool,
    baseline_text: Option<&str>,
    private_values: &[String],
    now: &str,
) -> Result<()> {
    let computed_sha = baseline_text.map(|raw| safety::sha256_hex(raw.as_bytes()));
    record_file_baseline_with_hash_in_tx(
        tx,
        run_id,
        file_path,
        existed,
        computed_sha.as_deref(),
        baseline_text,
        private_values,
        now,
    )
}

/// Records the pre-run baseline state of `file_path` for `run_id` under the per-run lock.
pub fn record_file_baseline(
    conn: &mut Connection,
    run_id: &str,
    file_path: &str,
    existed: bool,
    baseline_text: Option<&str>,
    private_values: &[String],
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_file_baseline_in_tx(
            &tx,
            run_id,
            file_path,
            existed,
            baseline_text,
            private_values,
            now,
        )?;
        tx.commit()?;
        Ok(())
    })
}

#[derive(Debug, Clone)]
struct FileBaselineRow {
    existed: bool,
    baseline_text: Option<String>,
    raw_sha256: Option<String>,
    unshowable: bool,
}

fn load_file_baseline(
    conn: &Connection,
    run_id: &str,
    file_path: &str,
) -> Result<Option<FileBaselineRow>> {
    let row: Option<(i64, Option<String>, Option<String>, i64)> = conn
        .query_row(
            "SELECT existed, baseline_text, raw_sha256, unshowable
             FROM blocks_v1_file_baselines
             WHERE run_id = ?1 AND file_path = ?2",
            params![run_id, file_path],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(row.map(|(ex, txt, sha, unsh)| FileBaselineRow {
        existed: ex != 0,
        baseline_text: txt,
        raw_sha256: sha,
        unshowable: unsh != 0,
    }))
}

fn load_baseline_seal(conn: &Connection, run_id: &str) -> Result<Option<bool>> {
    let row: Option<i64> = conn
        .query_row(
            "SELECT folder_scanned FROM blocks_v1_baseline_seals WHERE run_id = ?1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.map(|v| v != 0))
}

const MAX_SHOWABLE_FILE_BYTES: usize = 512 * 1024;
const MAX_FOLDER_SCAN_FILES: usize = 10_000;

fn list_all_baseline_paths(conn: &Connection, run_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT file_path FROM blocks_v1_file_baselines
         WHERE run_id = ?1
         ORDER BY file_path ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_run_folder_in_tx(conn: &Connection, run_id: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT run_folder FROM blocks_v1_run_local_meta WHERE run_id = ?1",
        params![run_id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
    .map_or(Ok(None), |s| Ok(Some(s)))
}

/// Lists files and symlinks in `root` using Git's own rule when `root` is inside a Git work tree
/// (`git ls-files -z --cached --others --exclude-standard`, so tracked `dist`/`target` files and
/// symlinks are included while `.gitignore`d artifacts are excluded), falling back to a recursive
/// directory walk skipping only `.git` and `.tamma` for non-Git folders (W4).
///
/// Returns `(paths, complete)` where `complete` is `false` if `max_files` is exceeded or any
/// directory could not be read — callers MUST treat `complete == false` as unshowable (no `yes`).
pub fn collect_run_folder_files_git_aware(root: &Path, max_files: usize) -> (Vec<String>, bool) {
    if !root.is_dir() {
        return (Vec::new(), false);
    }
    if let Ok(base_git) = tamma_git::Git::system() {
        if let Ok(guarded) = tamma_git::repo_guard::for_checks(&base_git, root, false) {
            if let Ok(out) = guarded
                .cmd(root)
                .env("GIT_NO_LAZY_FETCH", "1")
                .args([
                    "ls-files",
                    "-z",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                ])
                .run()
            {
                if out.success() {
                    if let Ok(stdout) = String::from_utf8(out.stdout) {
                        let mut files = Vec::new();
                        let mut complete = true;
                        for rel in stdout.split('\0').filter(|s| !s.is_empty()) {
                            if files.len() >= max_files {
                                complete = false;
                                break;
                            }
                            files.push(root.join(rel).to_string_lossy().into_owned());
                        }
                        files.sort();
                        files.dedup();
                        return (files, complete);
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut complete = true;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            complete = false;
            continue;
        };
        let mut children = Vec::new();
        for entry_res in entries {
            match entry_res {
                Ok(e) => children.push(e),
                Err(_) => complete = false,
            }
        }
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if matches!(name_str.as_ref(), ".git" | ".tamma") {
                continue;
            }
            let path = entry.path();
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => stack.push(path),
                Ok(ft) if ft.is_file() || ft.is_symlink() => {
                    if out.len() >= max_files {
                        complete = false;
                        out.sort();
                        out.dedup();
                        return (out, complete);
                    }
                    out.push(path.to_string_lossy().into_owned());
                }
                Ok(_) => {}
                Err(_) => complete = false,
            }
        }
    }
    out.sort();
    out.dedup();
    (out, complete)
}

/// Computes a compact multi-hunk unified line diff between `before` and `after` (T5) using an
/// LCS edit script with 1 line of context around each changed hunk, so distant edits in a long
/// file never duplicate unchanged intervening lines.
pub fn compute_unified_line_diff(before: &str, after: &str) -> String {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    if a == b {
        return String::new();
    }
    #[derive(Clone, Copy)]
    enum Op<'a> {
        Equal(&'a str),
        Remove(&'a str),
        Add(&'a str),
    }
    // Bound DP table for huge files to stay fast and memory-safe.
    let ops: Vec<Op<'_>> = if a.len().saturating_mul(b.len()) <= 250_000 {
        let m = a.len();
        let n = b.len();
        let mut dp = vec![vec![0u32; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if a[i] == b[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let mut out = Vec::with_capacity(m + n);
        let (mut i, mut j) = (0, 0);
        while i < m && j < n {
            if a[i] == b[j] {
                out.push(Op::Equal(a[i]));
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                out.push(Op::Remove(a[i]));
                i += 1;
            } else {
                out.push(Op::Add(b[j]));
                j += 1;
            }
        }
        while i < m {
            out.push(Op::Remove(a[i]));
            i += 1;
        }
        while j < n {
            out.push(Op::Add(b[j]));
            j += 1;
        }
        out
    } else {
        // O(N log N) Patience-style unique-anchor diff for large files (> 250,000 line pairs):
        // find lines that appear EXACTLY ONCE in both `a` and `b`, take their Longest Increasing
        // Subsequence (LIS) of `b` indices as invariant anchors, and diff only the gaps between
        // anchors. Even deleting a repeated line before 600+ unique lines matches all 600 unique
        // anchors without duplicating unchanged intervening lines.
        let mut a_counts: std::collections::HashMap<&str, (usize, usize)> =
            std::collections::HashMap::new();
        for (idx, line) in a.iter().enumerate() {
            let entry = a_counts.entry(*line).or_insert((0, idx));
            entry.0 += 1;
            entry.1 = idx;
        }
        let mut b_counts: std::collections::HashMap<&str, (usize, usize)> =
            std::collections::HashMap::new();
        for (idx, line) in b.iter().enumerate() {
            let entry = b_counts.entry(*line).or_insert((0, idx));
            entry.0 += 1;
            entry.1 = idx;
        }
        // Pairs `(a_idx, b_idx)` for lines unique in both `a` and `b`, sorted by `a_idx`.
        let mut unique_pairs: Vec<(usize, usize)> = Vec::new();
        for (a_idx, line) in a.iter().enumerate() {
            if a_counts.get(line).is_some_and(|&(c, _)| c == 1) {
                if let Some(&(1, b_idx)) = b_counts.get(line) {
                    unique_pairs.push((a_idx, b_idx));
                }
            }
        }
        // Compute LIS over `b_idx` in `unique_pairs` in O(K log K).
        let mut tails: Vec<usize> = Vec::new();
        let mut tail_pair_idx: Vec<usize> = Vec::new();
        let mut prev_pair: Vec<Option<usize>> = vec![None; unique_pairs.len()];
        for (pi, &(_, b_idx)) in unique_pairs.iter().enumerate() {
            let pos = tails.partition_point(|&v| v < b_idx);
            if pos == tails.len() {
                tails.push(b_idx);
                tail_pair_idx.push(pi);
            } else {
                tails[pos] = b_idx;
                tail_pair_idx[pos] = pi;
            }
            if pos > 0 {
                prev_pair[pi] = Some(tail_pair_idx[pos - 1]);
            }
        }
        let mut anchors: Vec<(usize, usize)> = Vec::with_capacity(tails.len());
        if let Some(&last_pi) = tail_pair_idx.last() {
            let mut cur = Some(last_pi);
            while let Some(pi) = cur {
                anchors.push(unique_pairs[pi]);
                cur = prev_pair[pi];
            }
            anchors.reverse();
        }

        let mut out = Vec::with_capacity(a.len() + b.len());
        let (mut ai, mut bi) = (0usize, 0usize);
        for (ax, bx) in anchors
            .into_iter()
            .chain(std::iter::once((a.len(), b.len())))
        {
            // Trim matching prefix/suffix inside each small gap between anchors.
            let mut gp = 0usize;
            while ai + gp < ax && bi + gp < bx && a[ai + gp] == b[bi + gp] {
                out.push(Op::Equal(a[ai + gp]));
                gp += 1;
            }
            let (ga_start, gb_start) = (ai + gp, bi + gp);
            let mut gs = 0usize;
            while ga_start < ax - gs && gb_start < bx - gs && a[ax - 1 - gs] == b[bx - 1 - gs] {
                gs += 1;
            }
            for l in &a[ga_start..(ax - gs)] {
                out.push(Op::Remove(l));
            }
            for l in &b[gb_start..(bx - gs)] {
                out.push(Op::Add(l));
            }
            for l in &a[(ax - gs)..ax] {
                out.push(Op::Equal(l));
            }
            if ax < a.len() {
                out.push(Op::Equal(a[ax]));
                ai = ax + 1;
                bi = bx + 1;
            }
        }
        out
    };

    // Group non-Equal ops into hunks with 1 line of surrounding context.
    let mut keep = vec![false; ops.len()];
    for (idx, op) in ops.iter().enumerate() {
        if !matches!(op, Op::Equal(_)) {
            if idx > 0 {
                keep[idx - 1] = true;
            }
            keep[idx] = true;
            if idx + 1 < ops.len() {
                keep[idx + 1] = true;
            }
        }
    }
    let mut lines = Vec::new();
    let mut in_hunk = false;
    let mut had_hunk = false;
    for (idx, op) in ops.iter().enumerate() {
        if keep[idx] {
            if !in_hunk && had_hunk {
                lines.push("@@ ... @@".to_owned());
            }
            in_hunk = true;
            had_hunk = true;
            match op {
                Op::Equal(s) => lines.push(format!(" {s}")),
                Op::Remove(s) => lines.push(format!("-{s}")),
                Op::Add(s) => lines.push(format!("+{s}")),
            }
        } else {
            in_hunk = false;
        }
    }
    lines.join("\n")
}

/// Durable server-answer expectation record persisted alongside each accepted block/report (R1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedRunExpectation {
    pub run_id: String,
    pub computer: String,
    pub flow: String,
    pub version: String,
    pub current_block_json: Option<String>,
    pub reported_block_routes_json: Option<String>,
    pub run_inputs_json: String,
    pub reported_state_json: String,
    pub exhausted_outer_counters_json: String,
    pub last_server_fingerprint: Option<String>,
}

/// Persists `exp` inside an existing transaction so block/report state and server-answer
/// expectations commit atomically in ONE write (R1).
pub fn save_run_expectation_in_tx(
    tx: &Connection,
    exp: &PersistedRunExpectation,
    now: &str,
) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO blocks_v1_run_expectations (
            run_id, computer, flow, version, current_block_json,
            reported_block_routes_json, run_inputs_json, reported_state_json,
            exhausted_outer_counters_json, last_server_fingerprint, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            exp.run_id,
            exp.computer,
            exp.flow,
            exp.version,
            exp.current_block_json,
            exp.reported_block_routes_json,
            exp.run_inputs_json,
            exp.reported_state_json,
            exp.exhausted_outer_counters_json,
            exp.last_server_fingerprint,
            now,
        ],
    )?;
    Ok(())
}

/// Persists `exp` under the per-run lock.
pub fn save_run_expectation(
    conn: &mut Connection,
    exp: &PersistedRunExpectation,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(&exp.run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        save_run_expectation_in_tx(&tx, exp, now)?;
        tx.commit()?;
        Ok(())
    })
}

/// Loads persisted server-answer expectations for `run_id`, if any.
pub fn load_run_expectation(
    conn: &Connection,
    run_id: &str,
) -> Result<Option<PersistedRunExpectation>> {
    let row = conn
        .query_row(
            "SELECT computer, flow, version, current_block_json,
                    reported_block_routes_json, run_inputs_json, reported_state_json,
                    exhausted_outer_counters_json, last_server_fingerprint
             FROM blocks_v1_run_expectations
             WHERE run_id = ?1",
            params![run_id],
            |r| {
                Ok(PersistedRunExpectation {
                    run_id: run_id.to_owned(),
                    computer: r.get(0)?,
                    flow: r.get(1)?,
                    version: r.get(2)?,
                    current_block_json: r.get(3)?,
                    reported_block_routes_json: r.get(4)?,
                    run_inputs_json: r.get(5)?,
                    reported_state_json: r.get(6)?,
                    exhausted_outer_counters_json: r.get(7)?,
                    last_server_fingerprint: r.get(8)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

/// Derives the daemon-owned last-answer button state (R9: CONTRACT line 94 & 98) from the `no`
/// button of the most recently answered flow card for `run_id`.
pub fn derive_last_answer_state(conn: &Connection, run_id: &str) -> Result<Value> {
    let move_st = one_move::load_state(conn, run_id)?;
    let run_ended = matches!(move_st.begun, BegunState::RunAlreadyFinished);
    let stop_pressed_while_report_may_be_out =
        move_st.late_no_stop_pressed && move_st.report_may_be_out_block.is_some();
    let Some(last_card) = load_last_answered_flow_card(conn, run_id)? else {
        return Ok(json!({
            "has_last_answer": false,
            "run_ended": run_ended,
            "ended_from_another_computer": false,
            "stop_pressed_while_report_may_be_out": stop_pressed_while_report_may_be_out,
            "server_answered_end": run_ended,
            "effect": "default",
        }));
    };
    let no_btn = last_card.buttons.iter().find(|b| b.is_no);
    let effect = match no_btn {
        Some(nb) if nb.app_word == "No, end the run" || nb.app_word == "End the run" => {
            "end_the_run"
        }
        Some(nb) if nb.app_word == "No, work on it again" || nb.app_word == "Work on it again" => {
            "work_on_it_again"
        }
        Some(nb) if nb.takes_words == "must_be_filled" => "ask_me",
        _ => "default",
    };
    let summary = last_card
        .answered_choice
        .as_deref()
        .and_then(|cid| last_card.buttons.iter().find(|b| b.id == cid))
        .map(|b| {
            if !b.label.is_empty() {
                b.label.clone()
            } else {
                b.id.clone()
            }
        });
    Ok(json!({
        "has_last_answer": true,
        "run_ended": run_ended,
        "ended_from_another_computer": false,
        "stop_pressed_while_report_may_be_out": stop_pressed_while_report_may_be_out,
        "server_answered_end": run_ended,
        "effect": effect,
        "last_answer_summary": summary,
        "last_answer_author": "person",
    }))
}

/// Computes a live `(version_sum, digest)` directly from SQLite step texts AND real on-disk
/// Single-snapshot helper (R7): reads `blocks_v1_texts` and each tracked file ONCE, deriving
/// Result of a single unified disk + store snapshot for a card (W4, X11, Z4).
pub(crate) struct LiveWorkAndFilesSnapshot {
    pub version_sum: u32,
    pub digest: String,
    pub changed_files: Vec<Value>,
    pub all_showable: bool,
    pub unshowable_reason: Option<String>,
}

/// Computes BOTH the live `(version_sum, digest)` AND the cleaned `changed_files` display array
/// from the exact same bytes so the card can never show different bytes than the digest authorizes.
///
/// W4: compares the union of `tracked_files`, all saved pre-run baselines (so deleted files and
/// deleted folders are never hidden), and a live Git-aware scan of `run_folder` (so files created
/// after the card opened are noticed at answer time).
/// X11: keeps binary files (new, changed, deleted) visible in `changed_files` while setting
/// `all_showable = false` (no `yes`).
/// Z4: populates `earlier_state_unknown` with summary + full current content, and sets
/// `all_showable = false` whenever a changed file is binary, too large, uncleanable, or scanned
/// incompletely.
pub(crate) fn compute_live_work_and_changed_files_snapshot(
    conn: &Connection,
    run_id: &str,
    reads: &[String],
    tracked_files: &[String],
    private_values: &[String],
) -> Result<LiveWorkAndFilesSnapshot> {
    let mut ver_sum = 0u32;
    let mut digest_input = String::new();
    if reads.is_empty() {
        for saved in safety::list_all_latest_versions_oldest_first(conn, run_id)? {
            ver_sum = ver_sum.saturating_add(saved.version);
            digest_input.push_str("step:");
            digest_input.push_str(&saved.step_id);
            digest_input.push(':');
            digest_input.push_str(&saved.version.to_string());
            digest_input.push(':');
            digest_input.push_str(&saved.sha256);
            digest_input.push('\n');
        }
    } else {
        for step in reads {
            if let Some(saved) = safety::latest_version(conn, run_id, step)? {
                ver_sum = ver_sum.saturating_add(saved.version);
                digest_input.push_str("step:");
                digest_input.push_str(step);
                digest_input.push(':');
                digest_input.push_str(&saved.version.to_string());
                digest_input.push(':');
                digest_input.push_str(&saved.sha256);
                digest_input.push('\n');
            } else {
                digest_input.push_str("step:");
                digest_input.push_str(step);
                digest_input.push_str(":not_made\n");
            }
        }
    }

    let seal_opt = load_baseline_seal(conn, run_id)?;
    let folder_scanned = seal_opt.unwrap_or(false);
    let mut all_showable = true;
    let mut unshowable_reason: Option<String> = None;
    let mut mark_unshowable = |reason: &str| {
        all_showable = false;
        if unshowable_reason.is_none() {
            unshowable_reason = Some(reason.to_owned());
        }
    };

    // Preserve caller `tracked_files` order first, then append any additional baseline or live
    // folder paths in deterministic sorted order so existing ordering guarantees stay intact while
    // deletions and newly created files are never missed (W4).
    let tracked_set: std::collections::HashSet<&str> =
        tracked_files.iter().map(String::as_str).collect();
    let mut all_paths: Vec<String> = Vec::with_capacity(tracked_files.len());
    let mut seen_paths: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(tracked_files.len());
    for p in tracked_files {
        if seen_paths.insert(p.clone()) {
            all_paths.push(p.clone());
        }
    }
    let mut extra_paths: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for base_path in list_all_baseline_paths(conn, run_id)? {
        if !seen_paths.contains(&base_path) {
            extra_paths.insert(base_path);
        }
    }
    if let Some(rf) = load_run_folder_in_tx(conn, run_id)? {
        let rf_path = Path::new(&rf);
        if rf_path.is_dir() {
            let (live_files, live_complete) =
                collect_run_folder_files_git_aware(rf_path, MAX_FOLDER_SCAN_FILES);
            for p in live_files {
                if !seen_paths.contains(&p) {
                    extra_paths.insert(p);
                }
            }
            if !live_complete {
                mark_unshowable(
                    "The folder has too many files or could not be scanned completely; changes cannot be confirmed.",
                );
            }
            if seal_opt == Some(false) {
                mark_unshowable(
                    "The folder scan before the run was incomplete; changes cannot be confirmed.",
                );
            }
        } else {
            mark_unshowable("The run folder no longer exists on disk.");
            digest_input.push_str("run_folder:missing\n");
        }
    }
    all_paths.extend(extra_paths);

    let mut changed_files = Vec::with_capacity(all_paths.len());
    for file_path in &all_paths {
        let Ok(cleaned_path_res) = safety::scan_and_clean(file_path, private_values) else {
            mark_unshowable("A changed file path contains content that cannot be shown safely.");
            digest_input.push_str("file:uncleanable_path\n");
            continue;
        };
        let cleaned_path = cleaned_path_res.text;
        let baseline = load_file_baseline(conn, run_id, file_path)?;
        match std::fs::symlink_metadata(Path::new(file_path)) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target_str = match std::fs::read_link(Path::new(file_path)) {
                    Ok(t) => t.to_string_lossy().into_owned(),
                    Err(_) => {
                        mark_unshowable("A symlink target could not be read.");
                        digest_input.push_str("file:");
                        digest_input.push_str(file_path);
                        digest_input.push_str(":symlink_unreadable\n");
                        continue;
                    }
                };
                let raw_tag = format!("symlink:{target_str}");
                let sha = safety::sha256_hex(raw_tag.as_bytes());
                if let Some(base) = &baseline {
                    if base.existed && base.raw_sha256.as_deref() == Some(sha.as_str()) {
                        digest_input.push_str("file:");
                        digest_input.push_str(file_path);
                        digest_input.push_str(":unchanged:");
                        digest_input.push_str(&sha);
                        digest_input.push('\n');
                        continue;
                    }
                }
                ver_sum = ver_sum.saturating_add(1);
                digest_input.push_str("file:");
                digest_input.push_str(file_path);
                digest_input.push_str(":symlink:");
                digest_input.push_str(&sha);
                digest_input.push('\n');
                let Ok(cleaned_target_res) = safety::scan_and_clean(&target_str, private_values)
                else {
                    mark_unshowable(
                        "A symlink target contains content that cannot be shown safely.",
                    );
                    changed_files.push(json!({
                        "path": cleaned_path,
                        "state": "changed",
                        "sha256": sha,
                        "summary": "Symlink target cannot be shown",
                    }));
                    continue;
                };
                let cleaned_target = cleaned_target_res.text;
                let file_state = match &baseline {
                    Some(base) if !base.existed => "new",
                    Some(_) => "changed",
                    None if folder_scanned => "new",
                    None => "earlier_state_unknown",
                };
                changed_files.push(json!({
                    "path": cleaned_path,
                    "state": file_state,
                    "content": cleaned_target,
                    "sha256": sha,
                    "summary": format!("Symlink -> {cleaned_target}"),
                }));
            }
            Ok(meta) if meta.file_type().is_file() => match std::fs::read(Path::new(file_path)) {
                Ok(bytes) => {
                    let sha = safety::sha256_hex(&bytes);
                    // W5 / V3: compare raw fingerprints FIRST before cleaning or UTF-8 checks so
                    // an untouched project file with a zero byte or unclosed PEM header never
                    // blocks every `yes` button!
                    if let Some(base) = &baseline {
                        if base.existed && base.raw_sha256.as_deref() == Some(sha.as_str()) {
                            digest_input.push_str("file:");
                            digest_input.push_str(file_path);
                            digest_input.push_str(":unchanged:");
                            digest_input.push_str(&sha);
                            digest_input.push('\n');
                            continue;
                        }
                    }
                    ver_sum = ver_sum.saturating_add(1);

                    match std::str::from_utf8(&bytes) {
                        Ok(text) => {
                            if bytes.len() > MAX_SHOWABLE_FILE_BYTES {
                                let file_state = match &baseline {
                                    Some(base) if !base.existed => "new",
                                    Some(_) => "changed",
                                    None if folder_scanned => "new",
                                    None => "earlier_state_unknown",
                                };
                                mark_unshowable("One or more changed files are too large to show.");
                                digest_input.push_str("file:");
                                digest_input.push_str(file_path);
                                digest_input.push_str(":too_large:");
                                digest_input.push_str(&sha);
                                digest_input.push('\n');
                                changed_files.push(json!({
                                    "path": cleaned_path,
                                    "state": file_state,
                                    "size_bytes": bytes.len(),
                                    "sha256": sha,
                                    "summary": format!("File too large to show ({} bytes)", bytes.len()),
                                }));
                                continue;
                            }
                            let Ok(cleaned_text_res) = safety::scan_and_clean(text, private_values)
                            else {
                                mark_unshowable(
                                    "One or more changed files contain content that cannot be shown safely.",
                                );
                                digest_input.push_str("file:");
                                digest_input.push_str(file_path);
                                digest_input.push_str(":uncleanable:");
                                digest_input.push_str(&sha);
                                digest_input.push('\n');
                                changed_files.push(json!({
                                    "path": cleaned_path,
                                    "state": "changed",
                                    "sha256": sha,
                                    "summary": "Content cannot be shown",
                                }));
                                continue;
                            };
                            let cleaned_text = cleaned_text_res.text;
                            digest_input.push_str("file:");
                            digest_input.push_str(file_path);
                            digest_input.push_str(":text:");
                            digest_input.push_str(&sha);
                            digest_input.push('\n');

                            let (file_state, diff_text, summary_opt) = match &baseline {
                                Some(base) if !base.existed => {
                                    ("new", compute_unified_line_diff("", &cleaned_text), None)
                                }
                                Some(base) if base.existed && !base.unshowable => {
                                    if let Some(base_raw) = base.baseline_text.as_deref() {
                                        let cleaned_base = match safety::scan_and_clean(
                                            base_raw,
                                            private_values,
                                        ) {
                                            Ok(c) => c.text,
                                            Err(_) => {
                                                mark_unshowable(
                                                    "Earlier file state cannot be shown safely.",
                                                );
                                                changed_files.push(json!({
                                                    "path": cleaned_path,
                                                    "state": "changed",
                                                    "sha256": sha,
                                                    "summary": "Earlier state could not be shown",
                                                }));
                                                continue;
                                            }
                                        };
                                        let diff =
                                            compute_unified_line_diff(&cleaned_base, &cleaned_text);
                                        if diff.is_empty() {
                                            (
                                                "changed",
                                                String::new(),
                                                Some("Changed (line endings, trailing newline, or redacted value changed)"),
                                            )
                                        } else {
                                            ("changed", diff, None)
                                        }
                                    } else {
                                        (
                                            "changed",
                                            String::new(),
                                            Some("Earlier state could not be shown"),
                                        )
                                    }
                                }
                                Some(_) => (
                                    "changed",
                                    String::new(),
                                    Some("Earlier state could not be shown"),
                                ),
                                None if folder_scanned => {
                                    ("new", compute_unified_line_diff("", &cleaned_text), None)
                                }
                                None => (
                                    "earlier_state_unknown",
                                    String::new(),
                                    Some("Earlier state unknown — showing full current content"),
                                ),
                            };
                            let mut entry = json!({
                                "path": cleaned_path,
                                "state": file_state,
                                "diff": diff_text,
                                "content": cleaned_text,
                                "sha256": sha,
                            });
                            if let Some(summary) = summary_opt {
                                if let Some(obj) = entry.as_object_mut() {
                                    obj.insert("summary".into(), json!(summary));
                                }
                            }
                            changed_files.push(entry);
                        }
                        Err(_) => {
                            let bin_kind = match &baseline {
                                Some(base) if !base.existed => "new",
                                Some(_) => "changed",
                                None if folder_scanned => "new",
                                None => "earlier state unknown",
                            };
                            mark_unshowable(
                                "One or more binary files changed and cannot be shown.",
                            );
                            digest_input.push_str("file:");
                            digest_input.push_str(file_path);
                            digest_input.push_str(":binary:");
                            digest_input.push_str(&sha);
                            digest_input.push('\n');
                            changed_files.push(json!({
                                "path": cleaned_path,
                                "state": "binary",
                                "size_bytes": bytes.len(),
                                "sha256": sha,
                                "summary": format!(
                                    "Binary file ({bin_kind}, {} bytes) — content cannot be shown",
                                    bytes.len()
                                ),
                            }));
                        }
                    }
                }
                Err(_) => {
                    mark_unshowable("One or more files could not be read.");
                    digest_input.push_str("file:");
                    digest_input.push_str(file_path);
                    digest_input.push_str(":unreadable\n");
                }
            },
            Ok(_) => {
                if baseline.as_ref().is_some_and(|b| b.existed) {
                    ver_sum = ver_sum.saturating_add(1);
                    mark_unshowable(
                        "A file was replaced by a directory or special entry and cannot be shown.",
                    );
                    digest_input.push_str("file:");
                    digest_input.push_str(file_path);
                    digest_input.push_str(":replaced_by_non_file\n");
                    changed_files.push(json!({
                        "path": cleaned_path,
                        "state": "changed",
                        "summary": "File was replaced by a directory or special entry — cannot be shown",
                    }));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let deleted_by_run = is_file_recorded_deleted_by_run(conn, run_id, file_path)?;
                let is_explicitly_tracked = tracked_set.contains(file_path.as_str());
                if !is_explicitly_tracked {
                    if let Some(base) = &baseline {
                        if !base.existed && !deleted_by_run {
                            // Never existed before and still doesn't exist -> not a change.
                            continue;
                        }
                    }
                }
                let parent_exists = Path::new(file_path)
                    .parent()
                    .is_none_or(|p| p.as_os_str().is_empty() || p.is_dir());
                ver_sum = ver_sum.saturating_add(1);
                // X11: a deleted binary file cannot be shown and must strip `yes` while staying
                // visible in `changed_files`.
                let was_binary_or_unshowable = baseline
                    .as_ref()
                    .is_some_and(|b| b.existed && (b.unshowable || b.baseline_text.is_none()));
                if was_binary_or_unshowable {
                    mark_unshowable("A deleted binary file cannot be shown.");
                    digest_input.push_str("file:");
                    digest_input.push_str(file_path);
                    digest_input.push_str(":deleted_binary\n");
                    changed_files.push(json!({
                        "path": cleaned_path,
                        "state": "binary",
                        "summary": "Binary file (deleted) — content cannot be shown",
                    }));
                    continue;
                }
                let deleted_diff = match &baseline {
                    Some(base) if base.existed && !base.unshowable => {
                        if let Some(base_raw) = base.baseline_text.as_deref() {
                            match safety::scan_and_clean(base_raw, private_values) {
                                Ok(cleaned_base) => {
                                    compute_unified_line_diff(&cleaned_base.text, "")
                                }
                                Err(_) => String::new(),
                            }
                        } else {
                            String::new()
                        }
                    }
                    _ => String::new(),
                };
                digest_input.push_str("file:");
                digest_input.push_str(file_path);
                digest_input.push_str(":deleted\n");
                // T2 + W4: always list the deleted file in `changed_files` (even if its parent
                // folder is gone or it was deleted outside the run), and strip `yes` when
                // `!parent_exists || !deleted_by_run`.
                let summary = if !parent_exists {
                    mark_unshowable("A deleted file's parent folder is missing.");
                    "Deleted (parent folder missing)"
                } else if !deleted_by_run {
                    mark_unshowable("A file was deleted outside this run.");
                    "Deleted outside this run"
                } else {
                    "Deleted"
                };
                changed_files.push(json!({
                    "path": cleaned_path,
                    "state": "deleted",
                    "diff": deleted_diff,
                    "summary": summary,
                }));
            }
            Err(_) => {
                mark_unshowable("One or more files could not be read.");
                digest_input.push_str("file:");
                digest_input.push_str(file_path);
                digest_input.push_str(":unreadable\n");
            }
        }
    }
    let dig = if digest_input.is_empty() {
        String::new()
    } else {
        safety::sha256_hex(digest_input.as_bytes())
    };
    Ok(LiveWorkAndFilesSnapshot {
        version_sum: ver_sum,
        digest: dig,
        changed_files,
        all_showable,
        unshowable_reason,
    })
}

/// Computes live `(version_sum, digest)` directly from `blocks_v1_texts` and on-disk
/// `tracked_files` (delegating to [`compute_live_work_and_changed_files_snapshot`]).
/// Public so the daemon's real `DriverPort` (R11b) uses the exact same digest function as person
/// cards for level/Orchestrator answers.
pub fn compute_live_work_from_store_and_disk(
    conn: &Connection,
    run_id: &str,
    reads: &[String],
    tracked_files: &[String],
) -> Result<Option<(u32, String)>> {
    let snap =
        compute_live_work_and_changed_files_snapshot(conn, run_id, reads, tracked_files, &[])?;
    if !snap.all_showable {
        return Ok(None);
    }
    Ok(Some((snap.version_sum, snap.digest)))
}

/// Lists file paths recorded as deleted by steps of `run_id` over a separate read-only SQLite
/// connection to `db_path` (safe to call from `DriverPort::tracked_files` while `BlockDriver`
/// holds `&mut Connection` without deadlocking on the workflow connection mutex).
pub fn list_deleted_files_readonly(db_path: &Path, run_id: &str) -> Result<Vec<String>> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    let mut stmt = conn.prepare(
        "SELECT file_path FROM blocks_v1_deleted_files
         WHERE run_id = ?1
         ORDER BY file_path ASC",
    )?;
    let rows = stmt.query_map(params![run_id], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Lists distinct author account IDs for `step_id` (matching exact or suffix `/{step_id}`) over
/// a separate read-only SQLite connection so `pre_start_input` can enforce reviewer independence
/// without deadlocking on the workflow connection mutex (W2).
pub fn list_step_authors_readonly(
    db_path: &Path,
    run_id: &str,
    step_id: &str,
) -> Result<Vec<String>> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    let mut out = Vec::new();
    let suffix = format!("/{step_id}");
    let mut stmt = conn.prepare(
        "SELECT DISTINCT account_id FROM blocks_v1_ai_starts
         WHERE run_id = ?1 AND is_orchestrator = 0
           AND (step_id = ?2 OR step_id LIKE '%' || ?3)
         ORDER BY account_id ASC",
    )?;
    let rows = stmt.query_map(params![run_id, step_id, suffix], |r| r.get::<_, String>(0))?;
    for row in rows {
        let a = row?;
        if !a.is_empty() && !out.contains(&a) {
            out.push(a);
        }
    }
    Ok(out)
}

/// Checks whether `(program, program_version)` has a passing contract trial recorded in
/// `blocks_v1_program_trials` over a separate read-only SQLite connection (W9).
pub fn has_passed_program_trial_readonly(
    db_path: &Path,
    program: &str,
    program_version: &str,
) -> Result<bool> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    pre_start::has_passed_program_trial(&conn, program, program_version)
}

/// Checks whether `(program, program_version)` passed a real short contract trial (`tried_ok = 2`,
/// Y5, CONTRACT 114-115) over a separate read-only SQLite connection.
pub fn has_passed_real_program_trial_readonly(
    db_path: &Path,
    program: &str,
    program_version: &str,
) -> Result<bool> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    pre_start::has_passed_real_program_trial(&conn, program, program_version)
}

/// Computes a full [`LiveWorkSnapshot`] (version sum, digest over SQLite step texts + on-disk
/// tracked files, and live open points) over a separate read-only SQLite connection to `db_path`
/// (R11b). Safe to call from `DaemonDriverPort` while `BlockDriver` holds `&mut Connection`.
pub fn compute_live_work_snapshot_readonly(
    db_path: &Path,
    run_id: &str,
    reads: &[String],
    tracked_files: &[String],
) -> Result<Option<LiveWorkSnapshot>> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let Some((version, digest)) =
        compute_live_work_from_store_and_disk(&conn, run_id, reads, tracked_files)?
    else {
        return Ok(None);
    };
    let open_points = open_points::list_points(&conn, run_id)?
        .into_iter()
        .filter(|pt| pt.is_open())
        .map(|pt| OpenPointSnapshot {
            point_id: pt.point_id,
            kind: pt.kind,
            version: pt.subject_version,
        })
        .collect();
    Ok(Some(LiveWorkSnapshot {
        version,
        digest,
        open_points,
    }))
}

/// Item 11: checks whether an unanswered (`answered = 0`) `flow_question` card is already open
/// for `run_id` with the exact same `question_id`, `step_id`, live work snapshot, showability,
/// and live open points, so repeated `step_once_interactive` calls return it instead of
/// superseding it.
pub fn find_matching_open_flow_card(
    conn: &Connection,
    run_id: &str,
    question_id: &str,
    step_id: &str,
    reads: &[String],
    tracked_files: &[String],
    work_showable: bool,
) -> Result<Option<String>> {
    let cid: Option<String> = conn
        .query_row(
            "SELECT card_id FROM blocks_v1_open_cards
             WHERE run_id = ?1 AND answered = 0 AND card_kind = 'flow_question'
             ORDER BY created_at DESC, rowid DESC
             LIMIT 1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(card_id) = cid else {
        return Ok(None);
    };
    let Some(existing) = load_open_card(conn, &card_id)? else {
        return Ok(None);
    };
    if existing.question_id != question_id || existing.step_id != step_id {
        return Ok(None);
    }
    let live_snap = compute_live_work_from_store_and_disk(conn, run_id, reads, tracked_files)?;
    let (live_ver, live_dig, effective_showable) = match live_snap {
        Some((v, d)) => (v, d, work_showable),
        None => (0, String::new(), false),
    };
    if existing.shown_version != live_ver
        || existing.shown_digest != live_dig
        || existing.work_showable != effective_showable
    {
        return Ok(None);
    }
    let live_pts: Vec<OpenPointSnapshot> = open_points::list_points(conn, run_id)?
        .into_iter()
        .filter(|pt| pt.is_open())
        .map(|pt| OpenPointSnapshot {
            point_id: pt.point_id,
            kind: pt.kind,
            version: pt.subject_version,
        })
        .collect();
    if existing.shown_open_points != live_pts {
        return Ok(None);
    }
    Ok(Some(existing.card_id))
}

/// Persists an authoritative `blocks.v1` open card in `blocks_v1_open_cards` directly on a
/// mutable SQLite connection (used by both [`Workflows::blocks_v1_open_card`] and
/// [`BlockDriver::step_once_interactive`]).
/// T1: accepts `private_values` so `changed_files` and display payloads are scrubbed with the
/// Persists an open card on `conn` after scanning all displayable text against the
/// run's configured private values before persisting.
pub fn persist_open_card_on_conn(
    conn: &mut Connection,
    spec: OpenCardSpec,
    private_values: &[String],
    now: &str,
) -> Result<String> {
    persist_open_card_on_conn_inner(conn, spec, private_values, false, now, None)
}

/// Internal variant supporting test-only [`super::runner::RunnerFaults`] for rule-removal
/// mutation proofs (T4) and optional atomic `blocks_v1_ai_starts` completion (CC6).
#[cfg(any(test, feature = "test-fixtures"))]
pub(crate) fn persist_open_card_on_conn_with_faults(
    conn: &mut Connection,
    spec: OpenCardSpec,
    private_values: &[String],
    faults: super::runner::RunnerFaults,
    now: &str,
    finish_start_id: Option<&str>,
) -> Result<String> {
    persist_open_card_on_conn_inner(
        conn,
        spec,
        private_values,
        faults.skip_unshowable_yes_strip,
        now,
        finish_start_id,
    )
}

fn persist_open_card_on_conn_inner(
    conn: &mut Connection,
    spec: OpenCardSpec,
    private_values: &[String],
    skip_unshowable_yes_strip: bool,
    now: &str,
    finish_start_id: Option<&str>,
) -> Result<String> {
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
    let card_shows_work_files = matches!(
        spec.card_kind.as_str(),
        "flow_question" | "points_card" | "late_no"
    );
    let live_snap = if card_shows_work_files {
        compute_live_work_and_changed_files_snapshot(
            conn,
            &spec.run_id,
            &spec.reads,
            &spec.tracked_files,
            private_values,
        )?
    } else {
        LiveWorkAndFilesSnapshot {
            version_sum: 0,
            digest: String::new(),
            changed_files: Vec::new(),
            all_showable: true,
            unshowable_reason: None,
        }
    };
    let shown_version = live_snap.version_sum;
    let shown_digest = live_snap.digest;
    let effective_showable =
        skip_unshowable_yes_strip || (spec.work_showable && live_snap.all_showable);
    let snap_changed_files = live_snap.changed_files;
    let snap_unshowable_reason = live_snap.unshowable_reason;
    let prev_drv_opt = driver::load_driver_state(conn, &spec.run_id)?;
    let card_block_number = prev_drv_opt.as_ref().map(|s| s.block_number).unwrap_or(0);
    let prev_state_json = prev_drv_opt
        .map(|st| serde_json::to_string(&st))
        .transpose()
        .map_err(|e| WorkflowError::invalid(format!("serialize driver state: {e}")))?;
    let reads_json = serde_json::to_string(&spec.reads)
        .map_err(|e| WorkflowError::invalid(format!("serialize reads: {e}")))?;
    let files_json = serde_json::to_string(&spec.tracked_files)
        .map_err(|e| WorkflowError::invalid(format!("serialize tracked_files: {e}")))?;
    let pts_json = serde_json::to_string(&live_open_points)
        .map_err(|e| WorkflowError::invalid(format!("serialize open points: {e}")))?;
    // Defense in depth (CONTRACT line 171): if effective_showable became false (e.g. an
    // unreadable tracked file), filter flow_question buttons to only `no`, "Work on it again",
    // and "End the run".
    let effective_buttons: Vec<SavedCardButton> = if !effective_showable
        && spec.card_kind == "flow_question"
    {
        spec.buttons
            .into_iter()
            .filter(|b| b.is_no || b.app_word == "Work on it again" || b.app_word == "End the run")
            .collect()
    } else {
        spec.buttons
    };
    let buttons_json = serde_json::to_string(&effective_buttons)
        .map_err(|e| WorkflowError::invalid(format!("serialize buttons: {e}")))?;
    let display_json = {
        let mut disp_val = spec
            .card_display_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or_else(|| json!({}));
        if let Some(obj) = disp_val.as_object_mut() {
            if !spec.tracked_files.is_empty() || !snap_changed_files.is_empty() {
                // R7, W4 & X11: overwrite `changed_files` from the EXACT same single disk read
                // that produced `shown_digest`, and keep the list visible even when
                // `effective_showable` is false (e.g. binary, oversized, or deleted outside run).
                obj.insert("changed_files".into(), Value::Array(snap_changed_files));
            }
            if !effective_showable {
                if let Some(reason) = snap_unshowable_reason {
                    obj.insert("unshowable_reason".into(), json!(reason));
                }
            }
            if spec.card_kind == "flow_question" {
                if let Ok((checks, overall_checked_by)) =
                    who_checks::summarize_run_checks(conn, &spec.run_id)
                {
                    obj.entry("checked_by".to_owned())
                        .or_insert_with(|| json!(overall_checked_by));
                    obj.insert("checks".into(), Value::Array(checks));
                }
            }
        }
        disp_val.to_string()
    };

    global_run_locks().with_lock(&spec.run_id, || -> Result<String> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let move_st = one_move::load_state(&tx, &spec.run_id)?;
        if move_st.late_no_hold && spec.card_kind != "late_no" {
            return Err(WorkflowError::invalid(
                "cannot open a new card while a late-no card is unresolved",
            ));
        }
        // Supersede any earlier unanswered card for this run so only ONE card is open.
        tx.execute(
            "UPDATE blocks_v1_open_cards
             SET answered = 1, answered_choice = '__superseded__', answered_at = ?2
             WHERE run_id = ?1 AND answered = 0",
            params![spec.run_id, now],
        )?;
        tx.execute(
            "INSERT INTO blocks_v1_open_cards (
                card_id, run_id, card_kind, question_id, step_id,
                computer, flow, version, reads_json, tracked_files_json,
                shown_version, shown_digest, shown_open_points_json, work_showable,
                offers_tick, buttons_json, block_json, card_display_json,
                previous_driver_state_json, settled_point_ids_json,
                answered, answered_choice, answered_is_no, answered_by,
                answered_words, late_no_needs_words, answered_at, created_at, block_number
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, NULL,
                0, NULL, 0, NULL, NULL, 0, NULL, ?20, ?21
            )",
            params![
                spec.card_id,
                spec.run_id,
                spec.card_kind,
                spec.question_id,
                spec.step_id,
                spec.computer,
                spec.flow,
                spec.version,
                reads_json,
                files_json,
                i64::from(shown_version),
                shown_digest,
                pts_json,
                i64::from(effective_showable),
                i64::from(spec.offers_tick),
                buttons_json,
                spec.block_json,
                display_json,
                prev_state_json,
                now,
                i64::try_from(card_block_number).unwrap_or(i64::MAX),
            ],
        )?;
        if let Some(sid) = finish_start_id {
            pre_start::mark_ai_start_finished(&tx, sid, now)?;
        }
        tx.commit()?;
        Ok(spec.card_id)
    })
}

/// Authoritative writer for app-owned `blocks.v1` cards (R2): persists the exact open card row
/// (with `block_json`, `partial_option`, `tracked_files`, live hashes, live open points, and
/// cleaned display buttons matching `resolve_app_card_action`) for any `DriverOutcome` that needs a
/// person decision. Returns `Ok(Some(card_id))` when a card was written, or `Ok(None)` when
/// `outcome` does not open an app card.
#[allow(clippy::too_many_arguments)]
pub fn persist_app_card_for_outcome(
    conn: &mut Connection,
    block: &ServerBlock,
    outcome: &DriverOutcome,
    tracked_files: &[String],
    private_values: &[String],
    work_showable: bool,
    now: &str,
) -> Result<Option<String>> {
    persist_app_card_for_outcome_with_start_finish(
        conn,
        block,
        outcome,
        tracked_files,
        private_values,
        work_showable,
        now,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn persist_app_card_for_outcome_with_start_finish(
    conn: &mut Connection,
    block: &ServerBlock,
    outcome: &DriverOutcome,
    tracked_files: &[String],
    private_values: &[String],
    work_showable: bool,
    now: &str,
    finish_start_id: Option<&str>,
) -> Result<Option<String>> {
    let block_json = serde_json::to_string(block)
        .map_err(|e| WorkflowError::invalid(format!("serialize block: {e}")))?;
    let drv_st = driver::load_driver_state(conn, &block.run_id)?;
    let step_id = drv_st
        .as_ref()
        .and_then(|st| {
            st.frames
                .last()
                .map(|f| BlockDriver::canonical_step_name(st, f))
        })
        .unwrap_or_else(|| {
            block.definition["stage_id"]
                .as_str()
                .unwrap_or("block")
                .to_owned()
        });

    if let DriverOutcome::PreStartBlocked(PreStartDecision::PersonChecks { stage_id }) = outcome {
        // CC2: person chose `"I check it myself"` — only honored on a stage with `check`.
        // Shows the checked texts whole (matching `flow_question`) and offers ONLY two buttons
        // from `check.good` and `check.not_good` ("Not good" requires words; never `failed` or
        // `not_allowed`).
        let active_stage = drv_st
            .as_ref()
            .and_then(|st| st.frames.last())
            .and_then(|top| {
                let stages = if top.map_name == "inside" {
                    block.definition.pointer("/inside/stages")
                } else {
                    block.parts.get(&top.map_name).and_then(|m| m.get("stages"))
                }
                .and_then(Value::as_array)?;
                stages.iter().find(|s| {
                    s.get("stage_id").and_then(Value::as_str) == Some(top.stage_id.as_str())
                })
            });
        let Some(check_obj) = active_stage.and_then(|s| s.get("check")) else {
            return Ok(None);
        };
        let options: Vec<String> = active_stage
            .and_then(|s| s.get("options"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let good_opt = check_obj
            .get("good")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                options
                    .iter()
                    .find(|o| !matches!(o.as_str(), "failed" | "not_allowed"))
                    .cloned()
            })
            .unwrap_or_else(|| "ok".to_owned());
        let not_good_opt = check_obj
            .get("not_good")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                options
                    .iter()
                    .find(|o| {
                        o.as_str() != good_opt.as_str()
                            && !matches!(o.as_str(), "failed" | "not_allowed")
                    })
                    .cloned()
            })
            .unwrap_or_else(|| "needs_changes".to_owned());

        let stage_reads: Vec<String> = active_stage
            .and_then(|s| s.get("reads"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut work_items_json: Vec<Value> = Vec::new();
        let mut not_made_steps: Vec<String> = Vec::new();
        let mut resolved_reads: Vec<String> = Vec::new();
        if work_showable {
            let all_latest = safety::list_all_latest_versions_oldest_first(conn, &block.run_id)?;
            if stage_reads.is_empty() {
                for saved in all_latest {
                    resolved_reads.push(saved.step_id.clone());
                    work_items_json.push(json!({
                        "step_id": saved.step_id,
                        "title": saved.step_id,
                        "content": saved.text,
                        "version": saved.version,
                        "is_only_a_part": saved.is_only_a_part,
                    }));
                }
            } else {
                let block_prefix = block.definition["stage_id"].as_str().unwrap_or("block");
                for step in &stage_reads {
                    let bare = step.rsplit('/').next().unwrap_or(step.as_str());
                    let prefixed = format!("{block_prefix}/{step}");
                    let found = all_latest
                        .iter()
                        .find(|s| s.step_id == *step)
                        .or_else(|| all_latest.iter().find(|s| s.step_id == prefixed))
                        .or_else(|| all_latest.iter().find(|s| s.step_id == bare))
                        .or_else(|| {
                            if step.contains('/') {
                                None
                            } else {
                                all_latest
                                    .iter()
                                    .rev()
                                    .find(|s| s.step_id.rsplit('/').next() == Some(bare))
                            }
                        })
                        .cloned();
                    if let Some(saved) = found {
                        resolved_reads.push(saved.step_id.clone());
                        work_items_json.push(json!({
                            "step_id": saved.step_id,
                            "title": saved.step_id,
                            "content": saved.text,
                            "version": saved.version,
                            "is_only_a_part": saved.is_only_a_part,
                        }));
                    } else {
                        not_made_steps.push(step.clone());
                    }
                }
            }
        }

        let humanize_opt = |opt: &str| opt.replace('_', " ");
        let saved_buttons = vec![
            SavedCardButton {
                id: good_opt.clone(),
                is_yes: true,
                is_no: false,
                is_handover: false,
                takes_words: "may_stay_empty".to_owned(),
                next_step: String::new(),
                app_word: "Yes".to_owned(),
                label: format!("Yes — {}", humanize_opt(&good_opt)),
            },
            SavedCardButton {
                id: not_good_opt.clone(),
                is_yes: false,
                is_no: true,
                is_handover: false,
                takes_words: "must_be_filled".to_owned(),
                next_step: String::new(),
                app_word: "No".to_owned(),
                label: format!("No — {}", humanize_opt(&not_good_opt)),
            },
        ];
        let buttons_disp: Vec<Value> = saved_buttons
            .iter()
            .map(|b| {
                json!({
                    "id": b.id,
                    "label": b.label,
                    "is_yes": b.is_yes,
                    "is_no": b.is_no,
                    "takes_words": b.takes_words,
                })
            })
            .collect();
        let display = safety::clean_json_value_everywhere(
            &json!({
                "card_kind": "flow_question",
                "checked_by": who_checks::CheckedByKind::NotCheckedBySecondAi.as_str(),
                "question": active_stage
                    .and_then(|s| s.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("Check this work yourself"),
                "status_line": "You chose to check this work yourself (not checked by a second AI).",
                "work_items": work_items_json,
                "not_made_steps": not_made_steps,
                "buttons": buttons_disp,
            }),
            private_values,
        )?;
        let card_id = format!("person_check:{}:{}", block.run_id, uuid::Uuid::new_v4());
        persist_open_card_on_conn(
            conn,
            OpenCardSpec {
                card_id: card_id.clone(),
                run_id: block.run_id.clone(),
                card_kind: "flow_question".to_owned(),
                question_id: stage_id.clone(),
                step_id: stage_id.clone(),
                computer: block.computer.clone(),
                flow: block.flow.clone(),
                version: block.version.clone(),
                reads: resolved_reads,
                tracked_files: tracked_files.to_vec(),
                work_showable,
                offers_tick: false,
                buttons: saved_buttons,
                block_json: Some(block_json),
                card_display_json: Some(display.to_string()),
            },
            private_values,
            now,
        )?;
        return Ok(Some(card_id));
    }

    let (card_kind, question_id, card_step_id, reads, card_showable, buttons_disp, extra_display) =
        match outcome {
            DriverOutcome::NeedsPointsCard {
                open_point_ids,
                partial_steps,
            } => {
                let mut btns = vec![json!({
                    "id": "take_it_as_is",
                    "label": "Take it as it is",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                })];
                if BlockDriver::block_allows_give_direction(block) {
                    btns.push(json!({
                        "id": "work_on_it_again",
                        "label": "Work on it again",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }));
                }
                btns.push(json!({
                    "id": "end_the_run",
                    "label": "End the run",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                }));
                let pts = open_points::list_points(conn, &block.run_id)?;
                let open_disp: Vec<Value> = pts
                    .into_iter()
                    .filter(|p| p.is_open())
                    .map(|p| {
                        json!({
                            "point_id": p.point_id,
                            "kind": open_points::kind_as_str(p.kind),
                            "reason": p.reason,
                            "showable": p.showable,
                        })
                    })
                    .collect();
                (
                    "points_card",
                    "points_card".to_owned(),
                    step_id,
                    Vec::new(),
                    work_showable,
                    btns,
                    json!({
                        "card_kind": "points_card",
                        "question": "Still open before this part of the run can finish",
                        "status_line": format!("Still open: {} item(s)", open_point_ids.len()),
                        "open_points": open_disp,
                        "partial_steps": partial_steps,
                    }),
                )
            }
            DriverOutcome::NeedsFailedStepCard {
                stage_id,
                try_count,
                last_reason,
            } => {
                let partial_prefix = format!("{stage_id}::");
                let partial_opt = drv_st.as_ref().and_then(|st| {
                    st.last_partial_option
                        .as_deref()
                        .and_then(|s| s.strip_prefix(&partial_prefix))
                        .map(str::to_owned)
                });
                let has_without_it = drv_st
                    .as_ref()
                    .and_then(|st| st.frames.last())
                    .and_then(|top| {
                        let stages = if top.map_name == "inside" {
                            block.definition.pointer("/inside/stages")
                        } else {
                            block.parts.get(&top.map_name).and_then(|m| m.get("stages"))
                        }
                        .and_then(Value::as_array)?;
                        stages
                            .iter()
                            .find(|s| {
                                s.get("stage_id").and_then(Value::as_str)
                                    == Some(top.stage_id.as_str())
                            })
                            .and_then(|s| s.get("without_it"))
                    })
                    .is_some();
                let mut btns = vec![json!({
                    "id": "try_again",
                    "label": "Try again",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                })];
                if BlockDriver::block_allows_give_direction(block) {
                    btns.push(json!({
                        "id": "give_direction",
                        "label": "Give a direction",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "must_be_filled",
                    }));
                }
                if partial_opt.is_some() && work_showable {
                    btns.push(json!({
                        "id": "take_part",
                        "label": "Take the part",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }));
                }
                if has_without_it {
                    btns.push(json!({
                        "id": "go_on_without_it",
                        "label": "Go on without it",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }));
                }
                btns.push(json!({
                    "id": "end_the_run",
                    "label": "End the run",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                }));
                let status = last_reason
                    .as_deref()
                    .unwrap_or("This step could not finish after retrying.");
                (
                    "failed_step",
                    format!("failed:{stage_id}"),
                    stage_id.clone(),
                    vec![stage_id.clone()],
                    work_showable,
                    btns,
                    json!({
                        "card_kind": "failed_step",
                        "question": format!("Step `{stage_id}` needs your decision"),
                        "status_line": status,
                        "try_count": try_count,
                        "partial_option": partial_opt,
                    }),
                )
            }
            DriverOutcome::CircleLimitReached => (
                "circle_limit",
                "circle_limit".to_owned(),
                step_id,
                Vec::new(),
                true,
                vec![
                    json!({
                        "id": "go_on",
                        "label": "Go on",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }),
                    json!({
                        "id": "end_the_run",
                        "label": "End the run",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }),
                ],
                json!({
                    "card_kind": "circle_limit",
                    "question": "This part of the run has looped many times",
                    "status_line": "Do you want to go on or end the run?",
                }),
            ),
            DriverOutcome::WhereBlockNumberMismatch {
                saved_number,
                server_number,
            } => (
                "where_block_mismatch",
                "where_block_mismatch".to_owned(),
                step_id,
                Vec::new(),
                true,
                vec![
                    json!({
                        "id": "look_again",
                        "label": "Look again",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }),
                    json!({
                        "id": "end_the_run",
                        "label": "End the run",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }),
                ],
                json!({
                    "card_kind": "where_block_mismatch",
                    "question": "The server is at another place in this run than this computer",
                    "status_line": format!(
                        "This computer saved block {saved_number}, while the server reported block {server_number}."
                    ),
                }),
            ),
            DriverOutcome::StepNeedsCard {
                reason,
                has_other_ai,
                account_id,
                model,
            } => {
                // BB2 & BB13: non-transient provider condition (e.g. context_too_small, disk_full,
                // empty waiting_on) gets a card immediately; omit `"Choose another AI"` when there
                // is nothing else to choose.
                let mut btns = Vec::new();
                if *has_other_ai {
                    btns.push(json!({
                        "id": "choose_another_ai",
                        "label": "Choose another AI",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }));
                }
                btns.push(json!({
                    "id": "end_the_run",
                    "label": "End the run",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                }));
                (
                    "before_ai_start",
                    "step_needs_card".to_owned(),
                    step_id,
                    Vec::new(),
                    true,
                    btns,
                    json!({
                        "card_kind": "before_ai_start",
                        "question": "This AI cannot run this step",
                        "status_line": reason,
                        "account_id": account_id,
                        "model": model,
                    }),
                )
            }
            DriverOutcome::BriefTooLong {
                total_bytes,
                max_bytes,
                has_other_ai,
                account_id,
                model,
            } => {
                let mut btns = Vec::new();
                if *has_other_ai {
                    btns.push(json!({
                        "id": "choose_another_ai",
                        "label": "Choose another AI",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }));
                }
                btns.push(json!({
                    "id": "end_the_run",
                    "label": "End the run",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                }));
                (
                    "before_ai_start",
                    "brief_too_long".to_owned(),
                    step_id,
                    Vec::new(),
                    true,
                    btns,
                    json!({
                        "card_kind": "before_ai_start",
                        "question": "The input for this step is too long for this AI",
                        "status_line": format!(
                            "Prepared brief is {total_bytes} bytes (limit {max_bytes} bytes)."
                        ),
                        "account_id": account_id,
                        "model": model,
                    }),
                )
            }
            DriverOutcome::PreStartBlocked(PreStartDecision::ShowWhoChecksCard {
                reason,
                is_check_step,
                project_id,
                subject_version_key,
            }) => {
                // CC9: CONTRACT 4 choices ("Let the same model check in a fresh start"
                // [this time / always in this project], "I check it myself" [if check],
                // "Wait for another model", "End the run"); never "Choose another AI".
                let mut btns = vec![json!({
                    "id": "same_model_fresh",
                    "label": "Let the same model check in a fresh start",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                })];
                if project_id.as_deref().is_some_and(|p| !p.trim().is_empty()) {
                    btns.push(json!({
                        "id": "always_in_project",
                        "label": "Always in this project",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }));
                }
                if *is_check_step {
                    btns.push(json!({
                        "id": "i_check_myself",
                        "label": "I check it myself",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }));
                }
                btns.push(json!({
                    "id": "wait",
                    "label": "Wait for another model",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                }));
                btns.push(json!({
                    "id": "end_the_run",
                    "label": "End the run",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none",
                }));
                (
                    "who_checks",
                    "who_checks".to_owned(),
                    step_id,
                    Vec::new(),
                    true,
                    btns,
                    json!({
                        "card_kind": "who_checks",
                        "question": "Who may check this work?",
                        "status_line": reason,
                        "project_id": project_id,
                        "is_check_step": is_check_step,
                        "subject_version_key": subject_version_key,
                    }),
                )
            }
            DriverOutcome::PreStartBlocked(PreStartDecision::ShowStartCard(card)) => {
                let btns: Vec<Value> = card
                    .buttons
                    .iter()
                    .map(|b| match b {
                        StartCardButton::AllowOnce => json!({
                            "id": "yes",
                            "label": "Once",
                            "is_yes": false,
                            "is_no": false,
                            "takes_words": "none",
                        }),
                        StartCardButton::AllowLocalReadsForProject => json!({
                            "id": "always_in_project",
                            "label": "Always in this project",
                            "is_yes": false,
                            "is_no": false,
                            "takes_words": "none",
                        }),
                        StartCardButton::ChooseAnotherAi => json!({
                            "id": "choose_another_ai",
                            "label": "Choose another AI",
                            "is_yes": false,
                            "is_no": false,
                            "takes_words": "none",
                        }),
                        StartCardButton::TryAgain => json!({
                            "id": "try_again",
                            "label": "Try again",
                            "is_yes": false,
                            "is_no": false,
                            "takes_words": "none",
                        }),
                        StartCardButton::EndTheRun => json!({
                            "id": "end_the_run",
                            "label": "End the run",
                            "is_yes": false,
                            "is_no": false,
                            "takes_words": "none",
                        }),
                    })
                    .collect();
                let active_work_kind = drv_st
                    .as_ref()
                    .and_then(|st| st.frames.last())
                    .and_then(|top| {
                        let stages = if top.map_name == "inside" {
                            block.definition.pointer("/inside/stages")
                        } else {
                            block.parts.get(&top.map_name).and_then(|m| m.get("stages"))
                        }
                        .and_then(Value::as_array)?;
                        stages
                            .iter()
                            .find(|s| {
                                s.get("stage_id").and_then(Value::as_str)
                                    == Some(top.stage_id.as_str())
                            })
                            .and_then(|s| {
                                s.get("work")
                                    .and_then(Value::as_str)
                                    .or_else(|| s.get("stage_id").and_then(Value::as_str))
                            })
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| step_id.clone());
                (
                    "before_ai_start",
                    "before_ai_start".to_owned(),
                    step_id,
                    Vec::new(),
                    true,
                    btns,
                    json!({
                        "card_kind": "before_ai_start",
                        "question": "Before this AI starts",
                        "status_line": card.reason,
                        "work_kind": active_work_kind,
                        "project_id": card.project_id,
                        "program": card.program,
                        "program_version": card.program_version,
                        "account_id": card.account_id,
                        "model": card.model,
                        "needs_program_trial": card.cannot_be_allowed
                            && card.buttons.contains(&StartCardButton::TryAgain),
                    }),
                )
            }
            DriverOutcome::BlockedByGate(RestartDecision::WaitForOldAiCard { .. }) => (
                "old_ai_running",
                "old_ai_running".to_owned(),
                step_id,
                Vec::new(),
                true,
                vec![
                    json!({
                        "id": "look_again",
                        "label": "Look again",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }),
                    json!({
                        "id": "end_the_run",
                        "label": "End the run",
                        "is_yes": false,
                        "is_no": false,
                        "takes_words": "none",
                    }),
                ],
                json!({
                    "card_kind": "old_ai_running",
                    "question": "An earlier AI process may still be running",
                    "status_line": "Wait until the earlier AI stops, or end the run.",
                }),
            ),
            _ => return Ok(None),
        };

    let mut display_obj = extra_display;
    if let Some(m) = display_obj.as_object_mut() {
        m.insert("buttons".into(), Value::Array(buttons_disp));
    }
    let cleaned_display = safety::clean_json_value_everywhere(&display_obj, private_values)?;
    let card_id = format!(
        "app:{}:{}:{}",
        block.run_id,
        card_kind,
        uuid::Uuid::new_v4()
    );
    persist_open_card_on_conn_inner(
        conn,
        OpenCardSpec {
            card_id: card_id.clone(),
            run_id: block.run_id.clone(),
            card_kind: card_kind.to_owned(),
            question_id,
            step_id: card_step_id,
            computer: block.computer.clone(),
            flow: block.flow.clone(),
            version: block.version.clone(),
            reads,
            tracked_files: tracked_files.to_vec(),
            work_showable: card_showable,
            offers_tick: false,
            buttons: Vec::new(),
            block_json: Some(block_json),
            card_display_json: Some(cleaned_display.to_string()),
        },
        private_values,
        false,
        now,
        finish_start_id,
    )?;
    Ok(Some(card_id))
}

/// Persists a `where_block_mismatch` app card directly (used when the server returns a valid-form
/// 200 answer that contradicts this computer's local record, without auto-ending the run).
#[allow(clippy::too_many_arguments)]
pub fn persist_where_mismatch_card(
    conn: &mut Connection,
    run_id: &str,
    computer: &str,
    flow: &str,
    version: &str,
    reason: &str,
    block_json: Option<String>,
    private_values: &[String],
    now: &str,
) -> Result<String> {
    let display = safety::clean_json_value_everywhere(
        &json!({
            "card_kind": "where_block_mismatch",
            "question": "The server is at another place in this run than this computer",
            "status_line": reason,
            "buttons": [
                { "id": "look_again", "label": "Look again", "is_yes": false, "is_no": false, "takes_words": "none" },
                { "id": "end_the_run", "label": "End the run", "is_yes": false, "is_no": false, "takes_words": "none" },
            ],
        }),
        private_values,
    )?;
    let card_id = format!("app:{run_id}:where_block_mismatch:{}", uuid::Uuid::new_v4());
    persist_open_card_on_conn(
        conn,
        OpenCardSpec {
            card_id: card_id.clone(),
            run_id: run_id.to_owned(),
            card_kind: "where_block_mismatch".to_owned(),
            question_id: "where_block_mismatch".to_owned(),
            step_id: "where_block_mismatch".to_owned(),
            computer: computer.to_owned(),
            flow: flow.to_owned(),
            version: version.to_owned(),
            reads: Vec::new(),
            tracked_files: Vec::new(),
            work_showable: true,
            offers_tick: false,
            buttons: Vec::new(),
            block_json,
            card_display_json: Some(display.to_string()),
        },
        private_values,
        now,
    )
}

/// Inserts a replacement open card inside an existing `IMMEDIATE` transaction (used on
/// `void_reask` for both flow questions and `TakeItAsItIs` so the window immediately receives a
/// fresh card bound to the latest live snapshot and open points).
fn reopen_card_with_fresh_snapshot_in_tx(
    tx: &Connection,
    old: &SavedOpenCardRow,
    live_snap: Option<(u32, String)>,
    live_points: &[OpenPointSnapshot],
    private_values: &[String],
    now: &str,
) -> Result<String> {
    let new_card_id = format!("{}:reask:{}", old.card_id, uuid::Uuid::new_v4());
    let snap = compute_live_work_and_changed_files_snapshot(
        tx,
        &old.run_id,
        &old.reads,
        &old.tracked_files,
        private_values,
    )?;
    let shown_ver = snap.version_sum;
    let shown_dig = snap.digest;
    let effective_showable = live_snap.is_some() && old.work_showable && snap.all_showable;
    let changed_files_json = snap.changed_files;
    let unshowable_reason = snap.unshowable_reason;
    let stored_pts: Vec<StoredOpenPointSnapshot> = live_points
        .iter()
        .map(|pt| StoredOpenPointSnapshot {
            point_id: pt.point_id.clone(),
            kind: open_points::kind_as_str(pt.kind).to_owned(),
            version: pt.version,
        })
        .collect();
    let reads_json = serde_json::to_string(&old.reads)
        .map_err(|e| WorkflowError::invalid(format!("serialize reads: {e}")))?;
    let files_json = serde_json::to_string(&old.tracked_files)
        .map_err(|e| WorkflowError::invalid(format!("serialize tracked_files: {e}")))?;
    let pts_json = serde_json::to_string(&stored_pts)
        .map_err(|e| WorkflowError::invalid(format!("serialize open points: {e}")))?;
    let effective_buttons: Vec<SavedCardButton> = if !effective_showable
        && old.card_kind == "flow_question"
    {
        old.buttons
            .iter()
            .filter(|b| b.is_no || b.app_word == "Work on it again" || b.app_word == "End the run")
            .cloned()
            .collect()
    } else {
        old.buttons.clone()
    };
    let buttons_json = serde_json::to_string(&effective_buttons)
        .map_err(|e| WorkflowError::invalid(format!("serialize buttons: {e}")))?;
    let prev_state_json = driver::load_driver_state(tx, &old.run_id)?
        .map(|st| serde_json::to_string(&st))
        .transpose()
        .map_err(|e| WorkflowError::invalid(format!("serialize driver state: {e}")))?;
    // Refresh `offers_tick`, version/digest/open_points, `status_line`, `work_items`,
    // `not_made_steps`, `buttons`, and requested `sections` using the exact same pipeline as
    // `BlockDriver`, so a replacement card NEVER binds a fresh digest to stale displayed content.
    let fresh_offers_tick = if old.card_kind == "flow_question" {
        !live_points.is_empty()
    } else {
        old.offers_tick
    };
    let live_points_full: Vec<open_points::OpenPoint> = open_points::list_points(tx, &old.run_id)?
        .into_iter()
        .filter(|p| p.is_open())
        .collect();
    let points_summary = open_points::build_card_points_summary(tx, &old.run_id);
    let open_points_display: Vec<Value> = live_points_full
        .iter()
        .map(|p| {
            json!({
                "point_id": p.point_id,
                "kind": open_points::kind_as_str(p.kind),
                "version": p.subject_version,
                "reason": p.reason,
                "showable": p.showable,
            })
        })
        .collect();
    let buttons_display: Vec<Value> = effective_buttons
        .iter()
        .map(|b| {
            json!({
                "id": b.id,
                "label": b.label,
                "app_word": b.app_word,
                "is_yes": b.is_yes,
                "is_no": b.is_no,
                "takes_words": b.takes_words,
            })
        })
        .collect();
    let mut work_items_json: Vec<Value> = Vec::new();
    let mut not_made_steps: Vec<String> = Vec::new();
    if effective_showable {
        if old.reads.is_empty() {
            for saved in safety::list_all_latest_versions_oldest_first(tx, &old.run_id)? {
                work_items_json.push(json!({
                    "step_id": saved.step_id,
                    "title": saved.step_id,
                    "content": saved.text,
                    "version": saved.version,
                    "is_only_a_part": saved.is_only_a_part,
                }));
            }
        } else {
            for step in &old.reads {
                if let Some(saved) = safety::latest_version(tx, &old.run_id, step)? {
                    work_items_json.push(json!({
                        "step_id": saved.step_id,
                        "title": saved.step_id,
                        "content": saved.text,
                        "version": saved.version,
                        "is_only_a_part": saved.is_only_a_part,
                    }));
                } else {
                    not_made_steps.push(step.clone());
                }
            }
        }
    }
    let mut display_val: Value =
        serde_json::from_str(&old.card_display_json).unwrap_or_else(|_| json!({}));
    if let Some(obj) = display_val.as_object_mut() {
        obj.insert("shown_version".into(), json!(shown_ver));
        obj.insert("shown_digest".into(), json!(shown_dig));
        obj.insert("offers_tick".into(), json!(fresh_offers_tick));
        obj.insert("status_line".into(), json!(points_summary.status_line));
        obj.insert("open_points".into(), Value::Array(open_points_display));
        obj.insert("buttons".into(), Value::Array(buttons_display));
        obj.insert("work_items".into(), Value::Array(work_items_json));
        obj.insert("not_made_steps".into(), json!(not_made_steps));
        obj.insert("changed_files".into(), Value::Array(changed_files_json));
        if !effective_showable {
            if let Some(reason) = unshowable_reason {
                obj.insert("unshowable_reason".into(), json!(reason));
            }
        }
        // Always clear prior sections before rebuilding so stale sections can never survive.
        obj.insert("sections".into(), Value::Array(Vec::new()));
        if effective_showable {
            let mut headings_in_work: Vec<(String, String)> = Vec::new();
            if old.reads.is_empty() {
                for saved in safety::list_all_latest_versions_oldest_first(tx, &old.run_id)? {
                    headings_in_work.extend(BlockDriver::extract_markdown_headings(&saved.text));
                }
            } else {
                for step in &old.reads {
                    if let Some(saved) = safety::latest_version(tx, &old.run_id, step)? {
                        headings_in_work
                            .extend(BlockDriver::extract_markdown_headings(&saved.text));
                    }
                }
            }
            let requested_sections: Vec<String> = old
                .block_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<ServerBlock>(raw).ok())
                .and_then(|blk| blk.texts.get(&old.question_id).cloned())
                .and_then(|t| t.get("sections").and_then(Value::as_array).cloned())
                .map(|arr| {
                    arr.into_iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            if !requested_sections.is_empty() {
                let req_refs: Vec<&str> = requested_sections.iter().map(String::as_str).collect();
                let cleaned_sections = safety::lookup_and_clean_sections(
                    &req_refs,
                    &headings_in_work,
                    private_values,
                )?;
                let rendered: Vec<Value> = cleaned_sections
                    .into_iter()
                    .map(|(h, b)| json!({ "heading": h, "body": b }))
                    .collect();
                obj.insert("sections".into(), Value::Array(rendered));
            }
        }
    }
    let cleaned_display = safety::clean_json_value_everywhere(&display_val, private_values)?;
    let refreshed_display_json = cleaned_display.to_string();

    tx.execute(
        "UPDATE blocks_v1_open_cards
         SET answered = 1, answered_choice = '__void_reask__', answered_at = ?2
         WHERE card_id = ?1",
        params![old.card_id, now],
    )?;
    tx.execute(
        "INSERT INTO blocks_v1_open_cards (
            card_id, run_id, card_kind, question_id, step_id,
            computer, flow, version, reads_json, tracked_files_json,
            shown_version, shown_digest, shown_open_points_json, work_showable,
            offers_tick, buttons_json, block_json, card_display_json,
            previous_driver_state_json, settled_point_ids_json,
            answered, answered_choice, answered_is_no, answered_by,
            answered_words, late_no_needs_words, answered_at, created_at, block_number
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, NULL,
            0, NULL, 0, NULL, NULL, 0, NULL, ?20, ?21
        )",
        params![
            new_card_id,
            old.run_id,
            old.card_kind,
            old.question_id,
            old.step_id,
            old.computer,
            old.flow,
            old.version,
            reads_json,
            files_json,
            i64::from(shown_ver),
            shown_dig,
            pts_json,
            i64::from(effective_showable),
            i64::from(fresh_offers_tick),
            buttons_json,
            old.block_json,
            refreshed_display_json,
            prev_state_json,
            now,
            i64::try_from(old.block_number).unwrap_or(i64::MAX),
        ],
    )?;
    Ok(new_card_id)
}

/// Shared atomic reversal helper used by BOTH `blocks_v1.late_no` (when `NotBegun`) and
/// `blocks_v1.answer` (`AppCardAction::LateNoStopIt` when only an AI step had begun and no
/// block report could have gone out — CONTRACT line 97).
///
/// Clears any unsent report, resets `begun = NotBegun`, deletes the last visit's answer row,
/// records the durable text refusal, reopens settled points, converts withdrawn words into an
/// info-only open wish + open point, restores `previous_driver_state_json`, and takes the `no`
/// (or `handover`) route — or reopens asking for words if that `no` requires them.
/// Promotes all messages queued during a report inside the active `IMMEDIATE` transaction (BB8):
/// when `run_ended == true`, moves them to `move_st.draft_message`; when `run_ended == false`,
/// records each message as an open wish in `blocks_v1_wishes`.
fn promote_report_messages_in_tx(
    tx: &Connection,
    move_st: &mut one_move::RunMoveState,
    run_ended: bool,
    privs: &[String],
    now: &str,
) -> Result<bool> {
    let msgs = one_move::drain_report_messages_in_tx(tx, move_st, run_ended)?;
    let had_any = !msgs.is_empty() || (run_ended && move_st.draft_message.is_some());
    for (msg_id, text) in msgs {
        let wish_id = format!("msg:{}:{msg_id}", move_st.run_id);
        open_wish::record_open_wish_in_tx(
            tx,
            &move_st.run_id,
            &wish_id,
            &text,
            None,
            false,
            privs,
            now,
        )?;
    }
    Ok(had_any)
}

fn revert_last_answered_card_to_no_in_tx(
    tx: &Connection,
    run_id: &str,
    last_card: &SavedOpenCardRow,
    privs: &[String],
    now: &str,
) -> Result<(&'static str, Option<String>)> {
    let mut st = one_move::load_state(tx, run_id)?;
    if !st.report_in_flight {
        st.pending_report = None;
    }
    st.begun = BegunState::NotBegun;
    // BB8: promote any messages queued during the report into open wishes in the SAME tx.
    let _ = promote_report_messages_in_tx(tx, &mut st, false, privs, now)?;
    st.late_no_hold = false;
    one_move::save_state(tx, &st, now)?;

    tx.execute(
        "DELETE FROM blocks_v1_answers
         WHERE rowid = (
             SELECT rowid FROM blocks_v1_answers
             WHERE run_id = ?1 AND question_id = ?2
             ORDER BY answered_at DESC, rowid DESC
             LIMIT 1
         )",
        params![run_id, last_card.question_id],
    )?;
    refusals::record_no_to_text(
        tx,
        run_id,
        &last_card.question_id,
        &last_card.shown_digest,
        now,
    )?;
    if let Some(settled_raw) = last_card.settled_point_ids_json.as_deref() {
        let ids: Vec<String> = serde_json::from_str(settled_raw)
            .map_err(|e| WorkflowError::invalid(format!("corrupt settled_point_ids_json: {e}")))?;
        for pid in ids {
            tx.execute(
                "UPDATE blocks_v1_open_points
                 SET settled_for_version = NULL, settled_for_good = 0, settled_at = NULL
                 WHERE run_id = ?1 AND point_id = ?2",
                params![run_id, pid],
            )?;
        }
    }
    // S5 (CONTRACT line 95): ALSO reopen any open point that an app card ("Take it as it is",
    // "Take the part", "Go on without it") settled AFTER this answer was given.
    if let Some(ans_at) = last_card.answered_at.as_deref() {
        tx.execute(
            "UPDATE blocks_v1_open_points
             SET settled_for_version = NULL, settled_for_good = 0, settled_at = NULL
             WHERE run_id = ?1 AND settled_at IS NOT NULL AND settled_at >= ?2",
            params![run_id, ans_at],
        )?;
    }
    if let Some(withdrawn_w) = last_card.answered_words.as_deref() {
        tx.execute(
            "DELETE FROM blocks_v1_pending_words
             WHERE rowid = (
                 SELECT rowid FROM blocks_v1_pending_words
                 WHERE run_id = ?1 AND question_id = ?2
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT 1
             )",
            params![run_id, last_card.question_id],
        )?;
        let info_wish_id = format!(
            "withdrawn-words:{}:{}",
            last_card.question_id,
            uuid::Uuid::new_v4()
        );
        open_wish::record_open_wish_in_tx(
            tx,
            run_id,
            &info_wish_id,
            withdrawn_w,
            None,
            true,
            privs,
            now,
        )?;
    }
    let restored_st: Option<PersistedDriverState> =
        match last_card.previous_driver_state_json.as_deref() {
            Some(prev_raw) => Some(
                serde_json::from_str::<PersistedDriverState>(prev_raw).map_err(|e| {
                    WorkflowError::invalid(format!("corrupt previous_driver_state_json: {e}"))
                })?,
            ),
            None => None,
        };
    if let Some(ref prev_st) = restored_st {
        driver::save_driver_state_in_tx(tx, prev_st, now)?;
    }
    // Supersede any newer unanswered card so only one card is active.
    tx.execute(
        "UPDATE blocks_v1_open_cards
         SET answered = 1, answered_choice = '__superseded__', answered_at = ?2
         WHERE run_id = ?1 AND answered = 0 AND card_id != ?3",
        params![run_id, now, last_card.card_id],
    )?;

    let no_btn = last_card.buttons.iter().find(|b| b.is_no || b.is_handover);
    if let Some(nb) = no_btn {
        if nb.takes_words == "must_be_filled" {
            tx.execute(
                "UPDATE blocks_v1_open_cards
                 SET answered = 0, answered_choice = NULL, answered_is_no = 0,
                     answered_by = NULL, answered_words = NULL,
                     settled_point_ids_json = NULL, late_no_needs_words = 1,
                     answered_at = NULL
                 WHERE card_id = ?1",
                params![last_card.card_id],
            )?;
            return Ok(("needs_words_for_no", None));
        }
        if let (Some(raw_blk), Some(prev_st)) = (&last_card.block_json, &restored_st) {
            let blk: ServerBlock = serde_json::from_str(raw_blk)
                .map_err(|e| WorkflowError::invalid(format!("corrupt block_json on card: {e}")))?;
            let (after_no_st, next_label, _target) =
                BlockDriver::compute_transition_for_state(&blk, prev_st, &nb.id)?;
            let shown = ShownCard {
                run_id: run_id.to_owned(),
                question_id: last_card.question_id.clone(),
                step_id: last_card.step_id.clone(),
                shown_version: last_card.shown_version,
                shown_digest: last_card.shown_digest.clone(),
                work_showable: last_card.work_showable,
                open_points: last_card.shown_open_points.clone(),
                is_points_card: false,
                tick_default: false,
            };
            let no_ans = CardAnswer {
                question_id: last_card.question_id.clone(),
                choice: nb.id.clone(),
                is_yes: false,
                tick_checked: false,
                words: None,
                answered_by: Answerer::Person,
                opens_new_point: false,
            };
            let live = LiveWorkSnapshot {
                version: last_card.shown_version,
                digest: last_card.shown_digest.clone(),
                open_points: last_card.shown_open_points.clone(),
            };
            let _ = approvals::validate_and_record_answer(
                tx,
                &shown,
                &no_ans,
                &live,
                &next_label,
                now,
            )?;
            driver::save_driver_state_in_tx(tx, &after_no_st, now)?;
            tx.execute(
                "UPDATE blocks_v1_open_cards
                 SET answered = 1, answered_choice = ?2, answered_is_no = 1,
                     answered_by = 'person', answered_words = NULL,
                     settled_point_ids_json = '[]', late_no_needs_words = 0,
                     answered_at = ?3
                 WHERE card_id = ?1",
                params![last_card.card_id, nb.id, now],
            )?;
            return Ok(("reverted_to_question_with_no", Some(nb.id.clone())));
        }
    }
    tx.execute(
        "UPDATE blocks_v1_open_cards
         SET answered = 0, answered_choice = NULL, answered_is_no = 0,
             answered_by = NULL, answered_words = NULL,
             settled_point_ids_json = NULL, late_no_needs_words = 0,
             answered_at = NULL
         WHERE card_id = ?1",
        params![last_card.card_id],
    )?;
    Ok(("reverted_to_question_with_no", None))
}

/// Outcome of [`Workflows::blocks_v1_save_expectation_and_block`]: either the initialized/resumed
/// driver state (`Ok`) or `(blocking_outcome, persisted_card_id)` (`Err`).
pub type SaveExpectationBlockResult =
    std::result::Result<Option<PersistedDriverState>, (DriverOutcome, Option<String>)>;

/// Outcome of [`Workflows::blocks_v1_prepare_step_with_faults`] (U2).
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum PreparedBlockStep {
    Completed(DriverOutcome, Option<String>),
    RunAi(driver::PreparedAiStep),
}

impl Workflows {
    /// Returns the daemon's current list of private values for outbound redaction checks.
    pub fn blocks_v1_private_values(&self) -> Vec<String> {
        self.daemon_private_values()
    }

    fn daemon_private_values(&self) -> Vec<String> {
        self.blocks_v1_private_values
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Lists unconsumed app-card directives queued for `run_id`.
    pub fn blocks_v1_pending_card_actions(&self, run_id: &str) -> Result<Vec<PendingCardAction>> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT action_id, run_id, card_id, card_kind, action, created_at
                 FROM blocks_v1_card_actions
                 WHERE run_id = ?1 AND consumed = 0
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let rows = stmt
                .query_map(params![run_id], |r| {
                    Ok(PendingCardAction {
                        action_id: r.get(0)?,
                        run_id: r.get(1)?,
                        card_id: r.get(2)?,
                        card_kind: r.get(3)?,
                        action: r.get(4)?,
                        created_at: r.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Marks a queued app-card directive as consumed once the driver/host loop handles it.
    pub fn blocks_v1_consume_card_action(&self, action_id: &str) -> Result<()> {
        self.with_conn_mut(|conn| {
            conn.execute(
                "UPDATE blocks_v1_card_actions SET consumed = 1 WHERE action_id = ?1",
                params![action_id],
            )?;
            Ok(())
        })
    }

    /// Daemon-side helper: opens and persists an authoritative `blocks.v1` card in
    /// `blocks_v1_open_cards`, superseding any prior unanswered card for the same `run_id`.
    pub fn blocks_v1_open_card(&self, spec: OpenCardSpec) -> Result<String> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| persist_open_card_on_conn(conn, spec, &privs, &now))
    }

    /// Loads and serializes the single latest unanswered card for `run_id` in the exact wire shape
    /// returned by both `blocks_v1.open_card` and `blocks_v1.list` (CC8).
    fn load_latest_open_card_json(conn: &Connection, run_id: &str) -> Result<Option<Value>> {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT card_id, created_at FROM blocks_v1_open_cards
                 WHERE run_id = ?1 AND answered = 0
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT 1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((card_id, created_at)) = row else {
            return Ok(None);
        };
        let Some(card) = load_open_card(conn, &card_id)? else {
            return Ok(None);
        };
        let display: Value =
            serde_json::from_str(&card.card_display_json).unwrap_or_else(|_| json!({}));
        let all_live_points = open_points::list_points(conn, run_id)?;
        let pts: Vec<Value> = card
            .shown_open_points
            .iter()
            .map(|pt| {
                let full = all_live_points
                    .iter()
                    .find(|lp| lp.point_id == pt.point_id);
                json!({
                    "point_id": pt.point_id,
                    "kind": open_points::kind_as_str(pt.kind),
                    "version": pt.version,
                    "reason": full.map(|f| f.reason.as_str()).unwrap_or_else(|| open_points::kind_as_str(pt.kind)),
                    "showable": full.map(|f| f.showable).unwrap_or(true),
                })
            })
            .collect();
        Ok(Some(json!({
            "card_id": card.card_id,
            "card_kind": card.card_kind,
            "question_id": card.question_id,
            "step_id": card.step_id,
            "created_at": created_at,
            "shown_version": card.shown_version,
            "shown_digest": card.shown_digest,
            "shown_open_points": pts,
            "work_showable": card.work_showable,
            "offers_tick": card.offers_tick,
            "buttons": card.buttons,
            "late_no_needs_words": card.late_no_needs_words,
            "display": display,
        })))
    }

    /// `blocks_v1.open_card`: returns the single active (`answered = 0`) daemon-owned open card
    /// for `run_id` (including `late_no` cards) with its exact saved display payload, version,
    /// digest, open points, buttons, and daemon-derived `last_answer` button state (R9) so window
    /// reloads restore it identically.
    pub fn blocks_v1_get_open_card(&self, raw: Value) -> Result<Value> {
        let p: OpenCardReadParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.open_card params: {e}"))
        })?;
        self.read(|conn| {
            let last_answer = derive_last_answer_state(conn, &p.run_id)?;
            let card = Self::load_latest_open_card_json(conn, &p.run_id)?;
            let waiting_reason: Option<String> = conn
                .query_row(
                    "SELECT reason FROM blocks_v1_waiting_reasons WHERE run_id = ?1",
                    params![&p.run_id],
                    |r| r.get(0),
                )
                .optional()?;
            let draft_message = one_move::load_state(conn, &p.run_id)?.draft_message;
            Ok(json!({
                "run_id": p.run_id,
                "last_answer": last_answer,
                "card": card.unwrap_or(Value::Null),
                "waiting_reason": waiting_reason,
                "draft_message": draft_message,
            }))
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
    pub fn blocks_v1_stop(&self, raw: Value) -> Result<Value> {
        let p: StopParams = serde_json::from_value(raw)
            .map_err(|e| WorkflowError::invalid(format!("invalid blocks_v1.stop params: {e}")))?;
        let now = now_iso();
        let st = self.with_conn_mut(|conn| {
            global_run_locks().with_lock(&p.run_id, || {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut st = one_move::load_state(&tx, &p.run_id)?;
                st.stopped_by_person = true;
                st.pending_report = None;
                st.report_in_flight = false;
                one_move::save_state(&tx, &st, &now)?;
                // BB4: Stop drops any persisted held AI result in the SAME transaction.
                tx.execute(
                    "DELETE FROM blocks_v1_held_ai_results WHERE run_id = ?1",
                    params![&p.run_id],
                )?;
                tx.commit()?;
                Ok(st)
            })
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

    /// `blocks_v1.message`: records a person's message beside a run with a daemon-generated
    /// `wish_id` (never caller-supplied) and daemon-owned private values.
    pub fn blocks_v1_message(&self, raw: Value) -> Result<Value> {
        let p: MessageParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.message params: {e}"))
        })?;
        let now = now_iso();
        let privs = self.daemon_private_values();
        let wish_id = format!("msg:{}:{}", p.run_id, uuid::Uuid::new_v4());
        self.with_conn_mut(|conn| {
            let st = one_move::load_state(conn, &p.run_id)?;
            if st.report_in_flight {
                one_move::record_message_during_report(conn, &p.run_id, &p.text, &now)?;
                return Ok(json!({
                    "run_id": p.run_id,
                    "held_during_report": true,
                }));
            }
            open_wish::record_open_wish(
                conn, &p.run_id, &wish_id, &p.text, None, false, &privs, &now,
            )?;
            Ok(json!({
                "run_id": p.run_id,
                "wish_id": wish_id,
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
            // Read only the immutable `card_id -> run_id` mapping to acquire the per-run lock;
            // ALL card, run, open-point, and live-work reads + mutations happen inside ONE
            // `IMMEDIATE` transaction under that lock so nothing can race.
            let Some(run_id_key): Option<String> = conn
                .query_row(
                    "SELECT run_id FROM blocks_v1_open_cards WHERE card_id = ?1",
                    params![p.card_id],
                    |r| r.get(0),
                )
                .optional()?
            else {
                return Ok(json!({
                    "card_id": p.card_id,
                    "status": "unknown_card",
                    "message": "This card is no longer open.",
                }));
            };

            global_run_locks().with_lock(&run_id_key, || -> Result<Value> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let Some(saved_card) = load_open_card(&tx, &p.card_id)? else {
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

                let local_state = restart_recovery::get_local_run_state(&tx, &saved_card.run_id)?;
                let move_state = one_move::load_state(&tx, &saved_card.run_id)?;
                let app_action_preview = if saved_card.card_kind != "flow_question" {
                    resolve_app_card_action(&saved_card.card_kind, &p.button_id)
                } else {
                    None
                };
                // Item 9 / X3: `ReportKept426` and `CannotAskNow` runs are still open — `EndTheRun`
                // ALWAYS works (and `LookAgain`/`TryAgain` work on them too). `broken_form_ended`
                // also allows `"end_the_run"` to acknowledge and close the card.
                let is_broken_form_ack = saved_card.card_kind == "broken_form_ended"
                    && app_action_preview == Some(AppCardAction::EndTheRun);
                let is_refused_end_ack = saved_card.card_kind == "run_refused"
                    && app_action_preview == Some(AppCardAction::EndTheRun)
                    && serde_json::from_str::<Value>(&saved_card.card_display_json)
                        .ok()
                        .and_then(|v| v.get("end_refused").and_then(Value::as_bool))
                        .unwrap_or(false);
                let is_terminal = !is_broken_form_ack
                    && !is_refused_end_ack
                    && (matches!(local_state, None | Some(LocalRunState::Ended))
                        || move_state.stopped_by_person
                        || move_state.late_no_stop_pressed);
                let allowed_on_degraded_open = matches!(
                    app_action_preview,
                    Some(
                        AppCardAction::EndTheRun
                            | AppCardAction::LookAgain
                            | AppCardAction::TryAgain
                    )
                );
                if is_terminal
                    || (local_state != Some(LocalRunState::Open) && !allowed_on_degraded_open)
                {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "status": "run_not_open",
                        "message": "This run is no longer open.",
                    }));
                }
                if move_state.late_no_hold && saved_card.card_kind != "late_no" {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "status": "late_no_hold",
                        "message": "Finish the late-no choice (Stop it or Let it finish) first.",
                    }));
                }

                // 1. Non-flow app cards: dispatch strictly through `resolve_app_card_action` inside
                //    this single atomic `IMMEDIATE` transaction.
                if saved_card.card_kind != "flow_question" {
                    let Some(action) = app_action_preview else {
                        return Ok(json!({
                            "run_id": saved_card.run_id,
                            "card_id": saved_card.card_id,
                            "status": "unknown_button",
                            "message": "That button is not valid for this card.",
                        }));
                    };
                    let raw_words_opt = p.words.as_deref().filter(|w| !w.trim().is_empty());
                    if action == AppCardAction::GiveDirection && raw_words_opt.is_none() {
                        return Ok(json!({
                            "run_id": saved_card.run_id,
                            "card_id": saved_card.card_id,
                            "status": "words_required",
                            "message": "Please write your direction before choosing Give a direction.",
                        }));
                    }
                    let action_id = format!("act:{}:{}", saved_card.card_id, uuid::Uuid::new_v4());
                    let (status, consumed): (&'static str, i64) = match action {
                        AppCardAction::EndTheRun => {
                            let mut st = one_move::load_state(&tx, &saved_card.run_id)?;
                            st.stopped_by_person = true;
                            st.late_no_hold = false;
                            st.pending_report = None;
                            // BB4: End the run drops any persisted held AI result and waiting reason.
                            tx.execute(
                                "DELETE FROM blocks_v1_held_ai_results WHERE run_id = ?1",
                                params![&saved_card.run_id],
                            )?;
                            tx.execute(
                                "DELETE FROM blocks_v1_waiting_reasons WHERE run_id = ?1",
                                params![&saved_card.run_id],
                            )?;
                            // Z6 & BB5: when the run has no server block (e.g. a refused `/runs/start`
                            // card) OR when the person explicitly clicks "End the run" on a
                            // `run_refused` card (e.g. server refused `/end` and may not know),
                            // end the run locally right away and clear any pending start.
                            let has_block = saved_card.block_json.is_some()
                                || load_run_expectation(&tx, &saved_card.run_id)?
                                    .and_then(|e| e.current_block_json)
                                    .is_some();
                            if !has_block || is_refused_end_ack {
                                let _ = promote_report_messages_in_tx(
                                    &tx, &mut st, true, &privs, &now,
                                )?;
                                st.begun = BegunState::RunAlreadyFinished;
                                restart_recovery::upsert_local_run_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    LocalRunState::Ended,
                                    &now,
                                )?;
                                let end_outcome = match saved_card.card_kind.as_str() {
                                    "run_refused" => "refused",
                                    "broken_form_ended" => "broken_off",
                                    _ => "stopped",
                                };
                                upsert_unseen_end_report_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    end_outcome,
                                    None,
                                    &now,
                                )?;
                                restart_recovery::clear_sent_start_by_run_id_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    &now,
                                )?;
                            }
                            one_move::save_state(&tx, &st, &now)?;
                            ("action_applied", 1)
                        }
                        AppCardAction::LateNoStopIt => {
                            // BB4: "Stop it" drops any persisted held AI result atomically.
                            tx.execute(
                                "DELETE FROM blocks_v1_held_ai_results WHERE run_id = ?1",
                                params![&saved_card.run_id],
                            )?;
                            let mut st = one_move::load_state(&tx, &saved_card.run_id)?;
                            let display_val = serde_json::from_str::<Value>(
                                &saved_card.card_display_json,
                            )
                            .unwrap_or_else(|_| json!({}));
                            let target_card = display_val
                                .get("target_card_id")
                                .and_then(Value::as_str)
                                .and_then(|cid| load_open_card(&tx, cid).ok().flatten())
                                .or_else(|| {
                                    load_last_answered_flow_card(&tx, &saved_card.run_id)
                                        .ok()
                                        .flatten()
                                });
                            let current_block_num =
                                driver::load_driver_state(&tx, &saved_card.run_id)?
                                    .map(|d| d.block_number)
                                    .unwrap_or(0);
                            let target_block_num = target_card
                                .as_ref()
                                .map(|c| c.block_number)
                                .unwrap_or(current_block_num);
                            // S1 & S4: recompute `report_may_be_out` LIVE from the target
                            // question's block vs current block + live `one_move` state (never
                            // trusting a stale `display_val` after a clear refusal, and never
                            // reverting an earlier block that the server already closed!).
                            let question_in_earlier_block =
                                target_block_num > 0 && current_block_num > target_block_num;
                            let report_may_be_out = question_in_earlier_block
                                || st.report_in_flight
                                || st.report_had_uncertain_send
                                || st.report_may_be_out_block == Some(target_block_num)
                                || matches!(
                                    st.begun,
                                    BegunState::ReportMayHaveGoneOut { .. }
                                        | BegunState::RunAlreadyFinished
                                );
                            if !report_may_be_out {
                                // Item 4 (CONTRACT line 97): only the next AI step had begun and
                                // no block report could have gone out -> record withdrawal for
                                // every in-flight AI start so its late result is ignored, leave
                                // the stop-AI directive unconsumed (`consumed = 0`) for the host
                                // to cancel the running AI, and revert back to the question with
                                // `no`!
                                let running_starts: Vec<String> = {
                                    let mut stmt = tx.prepare(
                                        "SELECT start_id FROM blocks_v1_ai_starts
                                         WHERE run_id = ?1 AND finished_at IS NULL",
                                    )?;
                                    let rows = stmt
                                        .query_map(params![saved_card.run_id], |r| r.get(0))?
                                        .collect::<rusqlite::Result<Vec<String>>>()?;
                                    rows
                                };
                                for sid in running_starts {
                                    tx.execute(
                                        "INSERT OR IGNORE INTO blocks_v1_withdrawals (
                                            run_id, start_id, kind, outcome, saved_artifacts_summary, recorded_at
                                        ) VALUES (?1, ?2, 'late_no_stop', 'late_no_stopped', NULL, ?3)",
                                        params![saved_card.run_id, sid, now],
                                    )?;
                                }
                                if let Some(last_card) = target_card {
                                    let (rev_outcome, applied_no) =
                                        revert_last_answered_card_to_no_in_tx(
                                            &tx,
                                            &saved_card.run_id,
                                            &last_card,
                                            &privs,
                                            &now,
                                        )?;
                                    tx.execute(
                                        "INSERT INTO blocks_v1_card_actions (
                                            action_id, run_id, card_id, card_kind, action, consumed, created_at
                                        ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
                                        params![
                                            action_id,
                                            saved_card.run_id,
                                            saved_card.card_id,
                                            saved_card.card_kind,
                                            action.as_str(),
                                            now,
                                        ],
                                    )?;
                                    tx.execute(
                                        "UPDATE blocks_v1_open_cards
                                         SET answered = 1, answered_choice = ?2, answered_at = ?3
                                         WHERE card_id = ?1",
                                        params![saved_card.card_id, p.button_id, now],
                                    )?;
                                    tx.commit()?;
                                    let mut resp = json!({
                                        "run_id": saved_card.run_id,
                                        "card_id": saved_card.card_id,
                                        "action_id": action_id,
                                        "status": "action_applied",
                                        "action": action.as_str(),
                                        "outcome": rev_outcome,
                                        "message": "Stopped the next step and went back to the question with No.",
                                    });
                                    if let Some(choice) = applied_no {
                                        resp["applied_no_choice"] = json!(choice);
                                    }
                                    return Ok(resp);
                                }
                                st.late_no_hold = false;
                                st.begun = BegunState::NotBegun;
                                one_move::save_state(&tx, &st, &now)?;
                                ("action_applied", 0)
                            } else {
                                st.late_no_stop_pressed = true;
                                st.late_no_hold = false;
                                if !st.stopped_by_person && !st.report_in_flight {
                                    let Some(drv_st) =
                                        driver::load_driver_state(&tx, &saved_card.run_id)?
                                    else {
                                        return Err(WorkflowError::invalid(
                                            "cannot build stopped report without saved driver state",
                                        ));
                                    };
                                    let stopped_report = json!({
                                        "computer": saved_card.computer,
                                        "run_id": saved_card.run_id,
                                        "flow": saved_card.flow,
                                        "version": saved_card.version,
                                        "block": drv_st.block_id,
                                        "number": drv_st.block_number,
                                        "result": "stopped",
                                        "state": {},
                                    })
                                    .to_string();
                                    st.pending_report = Some(stopped_report);
                                }
                                one_move::save_state(&tx, &st, &now)?;
                                ("action_applied", 1)
                            }
                        }
                        AppCardAction::LateNoLetItFinish => {
                            let mut st = one_move::load_state(&tx, &saved_card.run_id)?;
                            st.late_no_hold = false;
                            one_move::save_state(&tx, &st, &now)?;
                            ("action_applied", 1)
                        }
                        AppCardAction::TakeItAsItIs => {
                            let live_pts = open_points::list_points(&tx, &saved_card.run_id)?;
                            let live_snaps: Vec<OpenPointSnapshot> = live_pts
                                .iter()
                                .filter(|pt| pt.is_open())
                                .map(|pt| OpenPointSnapshot {
                                    point_id: pt.point_id.clone(),
                                    kind: pt.kind,
                                    version: pt.subject_version,
                                })
                                .collect();
                            let unseen = live_snaps
                                .iter()
                                .any(|lp| !saved_card.shown_open_points.contains(lp));
                            if unseen {
                                let fresh_snap = compute_live_work_from_store_and_disk(
                                    &tx,
                                    &saved_card.run_id,
                                    &saved_card.reads,
                                    &saved_card.tracked_files,
                                )?;
                                let new_card_id = reopen_card_with_fresh_snapshot_in_tx(
                                    &tx,
                                    &saved_card,
                                    fresh_snap,
                                    &live_snaps,
                                    &privs,
                                    &now,
                                )?;
                                tx.commit()?;
                                return Ok(json!({
                                    "run_id": saved_card.run_id,
                                    "card_id": saved_card.card_id,
                                    "new_card_id": new_card_id,
                                    "status": "void_reask",
                                    "message": "New open points appeared while this card was open; please review again.",
                                }));
                            }
                            for sp in &saved_card.shown_open_points {
                                let is_showable = live_pts
                                    .iter()
                                    .any(|lp| lp.point_id == sp.point_id && lp.showable);
                                if !is_showable {
                                    continue;
                                }
                                if sp.kind == OpenPointKind::UnreadableMessage {
                                    tx.execute(
                                        "UPDATE blocks_v1_open_points
                                         SET settled_for_good = 1, settled_at = ?3
                                         WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
                                        params![saved_card.run_id, sp.point_id, now],
                                    )?;
                                } else {
                                    tx.execute(
                                        "UPDATE blocks_v1_open_points
                                         SET settled_for_version = subject_version, settled_at = ?3
                                         WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
                                        params![saved_card.run_id, sp.point_id, now],
                                    )?;
                                }
                            }
                            ("action_applied", 1)
                        }
                        AppCardAction::WorkOnItAgain => {
                            // Item 7 & M7 (CONTRACT line 62): require `block_json` and verify
                            // single non-stopped result + no state fields; restart at stage 0
                            // with fresh counters and carry open-point reasons + person refusals
                            // into the next round's brief.
                            let Some(raw_blk) = saved_card.block_json.as_deref() else {
                                return Ok(json!({
                                    "run_id": saved_card.run_id,
                                    "card_id": saved_card.card_id,
                                    "status": "unknown_button",
                                    "message": "Work on it again cannot be verified without the block definition.",
                                }));
                            };
                            let blk: ServerBlock = serde_json::from_str(raw_blk).map_err(|e| {
                                WorkflowError::invalid(format!("corrupt block_json on card: {e}"))
                            })?;
                            if !BlockDriver::block_allows_give_direction(&blk) {
                                return Ok(json!({
                                    "run_id": saved_card.run_id,
                                    "card_id": saved_card.card_id,
                                    "status": "unknown_button",
                                    "message": "Work on it again is not offered in a block with several results or state fields.",
                                }));
                            }
                            let first_stage = blk
                                .definition
                                .pointer("/inside/stages/0/stage_id")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    WorkflowError::invalid("block missing inside.stages[0]")
                                })?
                                .to_owned();
                            let Some(mut drv_st) =
                                driver::load_driver_state(&tx, &saved_card.run_id)?
                            else {
                                return Err(WorkflowError::invalid(
                                    "cannot apply Work on it again without saved driver state",
                                ));
                            };
                            drv_st.frames = vec![DriverFrame {
                                map_name: "inside".to_owned(),
                                stage_id: first_stage,
                            }];
                            drv_st.loops.clear();
                            drv_st.pending_end_result = None;
                            drv_st.last_app_action = Some(action.as_str().to_owned());
                            driver::save_driver_state_in_tx(&tx, &drv_st, &now)?;
                            // Also reset persisted step retry counters for the fresh round.
                            tx.execute(
                                "UPDATE blocks_v1_step_tries
                                 SET try_count = 0, last_failed_reason = NULL, updated_at = ?2
                                 WHERE run_id = ?1",
                                params![saved_card.run_id, now],
                            )?;
                            let mut reasons: Vec<String> =
                                open_points::list_points(&tx, &saved_card.run_id)?
                                    .into_iter()
                                    .filter(|pt| pt.is_open())
                                    .map(|pt| pt.reason)
                                    .collect();
                            for r in refusals::list_run_refusals(&tx, &saved_card.run_id)? {
                                reasons.push(format!("Refused: {r}"));
                            }
                            if !reasons.is_empty() {
                                let joined = format!(
                                    "Work on it again — open points and refusals from previous round: {}",
                                    reasons.join("; ")
                                );
                                let wid = format!(
                                    "rework:{}:{}",
                                    saved_card.card_id,
                                    uuid::Uuid::new_v4()
                                );
                                let _ = choice_with_words::save_pending_words_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    &wid,
                                    "work_on_it_again",
                                    "work_on_it_again",
                                    &joined,
                                    &privs,
                                    &now,
                                )?;
                            }
                            ("action_applied", 1)
                        }
                        AppCardAction::GoOnWithoutIt => {
                            // Item 6 (CONTRACT line 182): NEVER overwrite the step's real work text.
                            // On `failed_step`, require a `without_it` route on the stage, settle
                            // this failure without touching `blocks_v1_texts`, and advance along
                            // `without_it`.
                            if saved_card.card_kind == "failed_step" {
                                let Some(raw_blk) = saved_card.block_json.as_deref() else {
                                    return Ok(json!({
                                        "run_id": saved_card.run_id,
                                        "card_id": saved_card.card_id,
                                        "status": "unknown_button",
                                        "message": "This step does not declare a without_it route.",
                                    }));
                                };
                                let blk: ServerBlock =
                                    serde_json::from_str(raw_blk).map_err(|e| {
                                        WorkflowError::invalid(format!(
                                            "corrupt block_json on card: {e}"
                                        ))
                                    })?;
                                let Some(drv_st) =
                                    driver::load_driver_state(&tx, &saved_card.run_id)?
                                else {
                                    return Err(WorkflowError::invalid(
                                        "missing driver state for Go on without it",
                                    ));
                                };
                                let top = drv_st.frames.last().ok_or_else(|| {
                                    WorkflowError::invalid("driver state has no active frame")
                                })?;
                                let stage_opt = if top.map_name == "inside" {
                                    blk.definition
                                        .pointer("/inside/stages")
                                        .and_then(Value::as_array)
                                } else {
                                    blk.parts
                                        .get(&top.map_name)
                                        .and_then(|m| m.get("stages"))
                                        .and_then(Value::as_array)
                                }
                                .and_then(|arr| {
                                    arr.iter().find(|s| {
                                        s.get("stage_id").and_then(Value::as_str)
                                            == Some(top.stage_id.as_str())
                                    })
                                });
                                let Some(without_it_route) =
                                    stage_opt.and_then(|s| s.get("without_it"))
                                else {
                                    return Ok(json!({
                                        "run_id": saved_card.run_id,
                                        "card_id": saved_card.card_id,
                                        "status": "unknown_button",
                                        "message": "This step does not offer Go on without it.",
                                    }));
                                };
                                let (next_st, _next_label, _target) =
                                    BlockDriver::compute_transition_for_app_route(
                                        &blk,
                                        &drv_st,
                                        without_it_route,
                                        action.as_str(),
                                    )?;
                                tx.execute(
                                    "UPDATE blocks_v1_open_points
                                     SET settled_for_version = subject_version, settled_at = ?3
                                     WHERE run_id = ?1 AND subject_key = ?2
                                       AND kind IN ('failed', 'not_done')",
                                    params![saved_card.run_id, saved_card.step_id, now],
                                )?;
                                // V8: "Go on without it" after a part starts the partial count anew.
                                tx.execute(
                                    "DELETE FROM blocks_v1_step_tries
                                     WHERE run_id = ?1 AND step_id = ?2",
                                    params![
                                        saved_card.run_id,
                                        format!("__partial__:{}", saved_card.step_id)
                                    ],
                                )?;
                                driver::save_driver_state_in_tx(&tx, &next_st, &now)?;
                            }
                            // For `unreadable_message` (CONTRACT line 151): the message stays an
                            // open wish; only "Take it as it is" on the points card settles it for
                            // good.
                            ("action_applied", 1)
                        }
                        AppCardAction::GiveDirection => {
                            // Item 13 (CONTRACT lines 182 & 184): fail closed when `block_json` is
                            // missing; not offered in a block with several non-stopped results or
                            // a state field; resets failure count.
                            let Some(raw_blk) = saved_card.block_json.as_deref() else {
                                return Ok(json!({
                                    "run_id": saved_card.run_id,
                                    "card_id": saved_card.card_id,
                                    "status": "unknown_button",
                                    "message": "Give a direction cannot be verified without the block definition.",
                                }));
                            };
                            let blk: ServerBlock = serde_json::from_str(raw_blk).map_err(|e| {
                                WorkflowError::invalid(format!("corrupt block_json on card: {e}"))
                            })?;
                            if !BlockDriver::block_allows_give_direction(&blk) {
                                return Ok(json!({
                                    "run_id": saved_card.run_id,
                                    "card_id": saved_card.card_id,
                                    "status": "unknown_button",
                                    "message": "Give a direction is not offered in a block with several results or state fields.",
                                }));
                            }
                            if driver::load_driver_state(&tx, &saved_card.run_id)?.is_none() {
                                return Err(WorkflowError::invalid(
                                    "cannot apply Give a direction without saved driver state",
                                ));
                            }
                            let raw_w = raw_words_opt.unwrap_or_default();
                            let wid =
                                format!("dir:{}:{}", saved_card.step_id, uuid::Uuid::new_v4());
                            open_wish::record_open_wish_in_tx(
                                &tx,
                                &saved_card.run_id,
                                &wid,
                                raw_w,
                                None,
                                false,
                                &privs,
                                &now,
                            )?;
                            step_progress::reset_step_tries_in_tx(
                                &tx,
                                &saved_card.run_id,
                                &saved_card.step_id,
                                &now,
                            )?;
                            ("action_applied", 1)
                        }
                        AppCardAction::TakePart => {
                            // Item 6 (CONTRACT lines 64 & 182): NEVER overwrite the step's real
                            // work text! Refuse if unshowable; require block + driver state so
                            // the action is never consumed without advancing along the partial
                            // route.
                            if !saved_card.work_showable {
                                return Ok(json!({
                                    "run_id": saved_card.run_id,
                                    "card_id": saved_card.card_id,
                                    "status": "refused_unshowable",
                                    "message": "This partial work cannot be shown and cannot be taken.",
                                }));
                            }
                            let Some(raw_blk) = saved_card.block_json.as_deref() else {
                                return Err(WorkflowError::invalid(
                                    "cannot apply Take the part without saved block_json",
                                ));
                            };
                            let Some(drv_st) =
                                driver::load_driver_state(&tx, &saved_card.run_id)?
                            else {
                                return Err(WorkflowError::invalid(
                                    "cannot apply Take the part without saved driver state",
                                ));
                            };
                            let blk: ServerBlock = serde_json::from_str(raw_blk).map_err(|e| {
                                WorkflowError::invalid(format!("corrupt block_json on card: {e}"))
                            })?;
                            let display_val =
                                serde_json::from_str::<Value>(&saved_card.card_display_json)
                                    .unwrap_or_else(|_| json!({}));
                            // S9: NEVER guess `partial_option` from `partly[0]` or `"a_part"`.
                            // Require the exact partial option recorded for THIS step on the card
                            // display or `drv_st.last_partial_option` (`"{step_id}::{opt}"`).
                            let expected_prefix = format!("{}::", saved_card.step_id);
                            let Some(partial_opt) = display_val
                                .get("partial_option")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .or_else(|| {
                                    drv_st
                                        .last_partial_option
                                        .as_deref()
                                        .and_then(|s| s.strip_prefix(&expected_prefix))
                                        .map(str::to_owned)
                                })
                            else {
                                return Ok(json!({
                                    "run_id": saved_card.run_id,
                                    "card_id": saved_card.card_id,
                                    "status": "missing_partial_option",
                                    "message": "The step did not record which partial result it gave.",
                                }));
                            };
                            let (mut next_st, _next_label, _target) =
                                BlockDriver::compute_transition_for_state(
                                    &blk,
                                    &drv_st,
                                    &partial_opt,
                                )?;
                            next_st.last_partial_option = None;
                            // M6: settle ONLY this partial version (not future failures/parts)
                            // and record `settled_at` so S5 can reopen it on late-No.
                            tx.execute(
                                "UPDATE blocks_v1_open_points
                                 SET settled_for_version = subject_version, settled_at = ?3
                                 WHERE run_id = ?1 AND subject_key = ?2 AND kind = 'part'",
                                params![saved_card.run_id, saved_card.step_id, now],
                            )?;
                            // T6: reset `__partial__:<step>` when the part is taken so a future
                            // revisit to this step gets its fresh automatic retry.
                            step_progress::reset_step_tries_in_tx(
                                &tx,
                                &saved_card.run_id,
                                &format!("__partial__:{}", saved_card.step_id),
                                &now,
                            )?;
                            driver::save_driver_state_in_tx(&tx, &next_st, &now)?;
                            ("action_applied", 1)
                        }
                        AppCardAction::GoOn => {
                            // Item 7 (CONTRACT line 194) & R10: settle ONLY this circle
                            // standstill; NEVER clear flow counters (`drv_st.loops`) and NEVER
                            // write app words into `last_chosen_option`.
                            if let Some(mut drv_st) =
                                driver::load_driver_state(&tx, &saved_card.run_id)?
                            {
                                drv_st.last_app_action = Some(action.as_str().to_owned());
                                driver::save_driver_state_in_tx(&tx, &drv_st, &now)?;
                            }
                            ("action_applied", 1)
                        }
                        AppCardAction::TryAgain => {
                            // Item 7 (CONTRACT line 184): on `failed_step`, reset failure count
                            // immediately so the step gets a fresh round of tries.
                            if saved_card.card_kind == "failed_step" {
                                step_progress::reset_step_tries_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    &saved_card.step_id,
                                    &now,
                                )?;
                                ("action_applied", 1)
                            } else {
                                ("action_queued", 0)
                            }
                        }
                        AppCardAction::AllowOneStart => {
                            let work_kind =
                                serde_json::from_str::<Value>(&saved_card.card_display_json)
                                    .ok()
                                    .and_then(|v| {
                                        v.get("work_kind")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned)
                                    })
                                    .unwrap_or_else(|| saved_card.step_id.clone());
                            refusals::grant_single_start_yes(
                                &tx,
                                &saved_card.run_id,
                                &work_kind,
                                &now,
                            )?;
                            ("action_applied", 1)
                        }
                        AppCardAction::RefuseStart => {
                            let work_kind =
                                serde_json::from_str::<Value>(&saved_card.card_display_json)
                                    .ok()
                                    .and_then(|v| {
                                        v.get("work_kind")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned)
                                    })
                                    .unwrap_or_else(|| saved_card.step_id.clone());
                            refusals::record_no_to_ai_start(
                                &tx,
                                &saved_card.run_id,
                                &work_kind,
                                "refused by person before AI start",
                                &now,
                            )?;
                            ("action_applied", 1)
                        }
                        AppCardAction::AlwaysInProject => {
                            let display =
                                serde_json::from_str::<Value>(&saved_card.card_display_json).ok();
                            if saved_card.card_kind == "before_ai_start" {
                                let proj = display
                                    .as_ref()
                                    .and_then(|v| v.get("project_id"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let prog = display
                                    .as_ref()
                                    .and_then(|v| v.get("program"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let ver = display
                                    .as_ref()
                                    .and_then(|v| v.get("program_version"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty() && *s != "unknown");
                                if let (Some(proj), Some(prog), Some(ver)) = (proj, prog, ver) {
                                    pre_start::grant_local_reads(&tx, proj, prog, ver, &now)?;
                                    ("action_applied", 1)
                                } else {
                                    ("action_queued", 0)
                                }
                            } else if saved_card.card_kind == "who_checks" {
                                // CC11: persist "Always in this project" as an explicit,
                                // inspectable and revocable project setting (never offered
                                // without a project).
                                let Some(proj) = display
                                    .as_ref()
                                    .and_then(|v| v.get("project_id"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                else {
                                    return Ok(json!({
                                        "run_id": saved_card.run_id,
                                        "card_id": saved_card.card_id,
                                        "status": "unknown_button",
                                        "message": "Always in this project is not available without a project.",
                                    }));
                                };
                                who_checks::set_project_allow_same_model_fresh(
                                    &tx, proj, true, &now,
                                )?;
                                ("action_applied", 1)
                            } else {
                                ("action_queued", 0)
                            }
                        }
                        AppCardAction::UseSameModelFresh | AppCardAction::LetSameAiCheck => {
                            if saved_card.card_kind == "who_checks" {
                                let display =
                                    serde_json::from_str::<Value>(&saved_card.card_display_json)
                                        .ok();
                                let svk = display
                                    .as_ref()
                                    .and_then(|v| v.get("subject_version_key"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                who_checks::record_who_checks_once_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    &saved_card.step_id,
                                    svk,
                                    "use_same_model_fresh",
                                    &now,
                                )?;
                                ("action_applied", 1)
                            } else {
                                ("action_queued", 0)
                            }
                        }
                        AppCardAction::ICheckMyself => {
                            if saved_card.card_kind == "who_checks" {
                                let display =
                                    serde_json::from_str::<Value>(&saved_card.card_display_json)
                                        .ok();
                                let is_check_step = display
                                    .as_ref()
                                    .and_then(|v| v.get("is_check_step"))
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if !is_check_step {
                                    return Ok(json!({
                                        "run_id": saved_card.run_id,
                                        "card_id": saved_card.card_id,
                                        "status": "unknown_button",
                                        "message": "I check it myself is only offered for check steps.",
                                    }));
                                }
                                let svk = display
                                    .as_ref()
                                    .and_then(|v| v.get("subject_version_key"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                who_checks::record_who_checks_once_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    &saved_card.step_id,
                                    svk,
                                    "i_check_myself",
                                    &now,
                                )?;
                                ("action_applied", 1)
                            } else {
                                ("action_queued", 0)
                            }
                        }
                        AppCardAction::ChooseAnotherAi => {
                            // BB13: record per-step excluded AI `(account_id, model)` atomically.
                            let display =
                                serde_json::from_str::<Value>(&saved_card.card_display_json).ok();
                            let acct = display
                                .as_ref()
                                .and_then(|v| v.get("account_id"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .unwrap_or("");
                            let mdl = display
                                .as_ref()
                                .and_then(|v| v.get("model"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .unwrap_or("");
                            if !acct.is_empty() {
                                tx.execute(
                                    "INSERT OR REPLACE INTO blocks_v1_step_excluded_ais (
                                        run_id, canonical_step, account_id, model, excluded_at
                                    ) VALUES (?1, ?2, ?3, ?4, ?5)",
                                    params![
                                        &saved_card.run_id,
                                        &saved_card.step_id,
                                        acct,
                                        mdl,
                                        &now,
                                    ],
                                )?;
                            }
                            ("action_queued", 0)
                        }
                        AppCardAction::LookAgain | AppCardAction::WaitForAi => ("action_queued", 0),
                    };
                    tx.execute(
                        "INSERT INTO blocks_v1_card_actions (
                            action_id, run_id, card_id, card_kind, action, consumed, created_at
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            action_id,
                            saved_card.run_id,
                            saved_card.card_id,
                            saved_card.card_kind,
                            action.as_str(),
                            consumed,
                            now,
                        ],
                    )?;
                    tx.execute(
                        "UPDATE blocks_v1_open_cards
                         SET answered = 1, answered_choice = ?2, answered_at = ?3
                         WHERE card_id = ?1",
                        params![saved_card.card_id, p.button_id, now],
                    )?;
                    // T3 (CONTRACT lines 56 & 209): lift an active handover in the SAME write ONLY
                    // when the person answers a points card or a failed-step card (never on other
                    // app cards such as `late_no`, `before_ai_start`, `circle_limit`, etc.).
                    match saved_card.card_kind.as_str() {
                        "points_card" => {
                            orchestrator_boundary::clear_handover_on_person_answer_in_tx(
                                &tx,
                                &saved_card.run_id,
                                PersonCardKind::PointsCard,
                            )?;
                        }
                        "failed_step" => {
                            orchestrator_boundary::clear_handover_on_person_answer_in_tx(
                                &tx,
                                &saved_card.run_id,
                                PersonCardKind::FailedStepCard,
                            )?;
                        }
                        _ => {}
                    }
                    tx.commit()?;
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "action_id": action_id,
                        "status": status,
                        "action": action.as_str(),
                        "message": format!("Action `{}` recorded.", action.as_str()),
                    }));
                }

                // 2. Flow question card: validate button, tick permission, words permission, live
                //    open points, and live work snapshot ALL inside this same `IMMEDIATE` tx.
                let Some(btn) = saved_card.buttons.iter().find(|b| b.id == p.button_id) else {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "status": "unknown_button",
                        "message": "That choice is not offered on this card.",
                    }));
                };
                if p.tick_checked && !saved_card.offers_tick {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "status": "tick_not_offered",
                        "message": "This card does not offer a tick box.",
                    }));
                }
                let raw_words_opt = p.words.as_deref().filter(|w| !w.trim().is_empty());
                if raw_words_opt.is_some() && btn.takes_words == "none" {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "status": "words_not_allowed",
                        "message": "This choice does not take words.",
                    }));
                }
                if btn.takes_words == "must_be_filled" && raw_words_opt.is_none() {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "status": "words_required",
                        "message": "Please write your direction before choosing this option.",
                    }));
                }
                if (btn.is_yes || p.tick_checked) && !saved_card.work_showable {
                    return Ok(json!({
                        "run_id": saved_card.run_id,
                        "card_id": saved_card.card_id,
                        "question_id": saved_card.question_id,
                        "status": "refused_unshowable",
                        "message": "This work cannot be shown and cannot be accepted.",
                    }));
                }

                let live_open_points: Vec<OpenPointSnapshot> =
                    open_points::list_points(&tx, &saved_card.run_id)?
                        .into_iter()
                        .filter(|pt| pt.is_open())
                        .map(|pt| OpenPointSnapshot {
                            point_id: pt.point_id,
                            kind: pt.kind,
                            version: pt.subject_version,
                        })
                        .collect();
                let live_snap_opt = compute_live_work_from_store_and_disk(
                    &tx,
                    &saved_card.run_id,
                    &saved_card.reads,
                    &saved_card.tracked_files,
                )?;
                let (live_ver, live_dig) = match &live_snap_opt {
                    Some((v, d)) => (*v, d.clone()),
                    None if btn.is_yes || p.tick_checked => (
                        saved_card.shown_version.saturating_add(1),
                        "live-work-unavailable".to_owned(),
                    ),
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
                    words: raw_words_opt.map(str::to_owned),
                    answered_by: Answerer::Person,
                    opens_new_point: false,
                };
                let drv_st_opt = driver::load_driver_state(&tx, &saved_card.run_id)?;
                let computed_transition: Option<(PersistedDriverState, String)> =
                    match (&saved_card.block_json, &drv_st_opt) {
                        (Some(raw_blk), Some(drv_st)) => {
                            let blk: ServerBlock =
                                serde_json::from_str(raw_blk).map_err(|e| {
                                    WorkflowError::invalid(format!(
                                        "corrupt saved block_json on card: {e}"
                                    ))
                                })?;
                            let (next_st, next_label, _target) =
                                BlockDriver::compute_transition_for_state(&blk, drv_st, &btn.id)?;
                            Some((next_st, next_label))
                        }
                        _ => None,
                    };
                let next_step_label = computed_transition
                    .as_ref()
                    .map(|(_, l)| l.as_str())
                    .unwrap_or(btn.next_step.as_str());
                let out = approvals::validate_and_record_answer(
                    &tx,
                    &card,
                    &ans,
                    &live,
                    next_step_label,
                    &now,
                )?;
                let mut new_card_id_opt: Option<String> = None;
                match &out {
                    AnswerOutcome::Accepted {
                        settled_point_ids, ..
                    } => {
                        if btn.is_no {
                            refusals::record_no_to_text(
                                &tx,
                                &saved_card.run_id,
                                &saved_card.question_id,
                                &saved_card.shown_digest,
                                &now,
                            )?;
                        } else if btn.is_yes {
                            refusals::clear_text_refusal_by_person_yes(
                                &tx,
                                &saved_card.run_id,
                                &saved_card.question_id,
                            )?;
                        }
                        for pid in settled_point_ids {
                            tx.execute(
                                "UPDATE blocks_v1_open_points
                                 SET settled_for_version = subject_version
                                 WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
                                params![saved_card.run_id, pid],
                            )?;
                        }
                        if let Some(raw_w) = raw_words_opt {
                            let wid =
                                format!("w:{}:{}", saved_card.question_id, uuid::Uuid::new_v4());
                            let _ = choice_with_words::save_pending_words_in_tx(
                                &tx,
                                &saved_card.run_id,
                                &wid,
                                &saved_card.question_id,
                                &btn.id,
                                raw_w,
                                &privs,
                                &now,
                            )?;
                        }
                        let settled_json =
                            serde_json::to_string(settled_point_ids).map_err(|e| {
                                WorkflowError::invalid(format!("serialize settled points: {e}"))
                            })?;
                        tx.execute(
                            "UPDATE blocks_v1_open_cards
                             SET answered = 1, answered_choice = ?2, answered_is_no = ?3,
                                 answered_by = 'person', answered_words = ?4,
                                 settled_point_ids_json = ?5, late_no_needs_words = 0,
                                 answered_at = ?6
                             WHERE card_id = ?1",
                            params![
                                saved_card.card_id,
                                btn.id,
                                i64::from(btn.is_no),
                                raw_words_opt,
                                settled_json,
                                now,
                            ],
                        )?;
                        // Item 3: every new accepted answer begins with `BegunState::NotBegun`
                        // atomically in the same write so a late-No before the next AI starts
                        // is never treated as already begun.
                        let mut move_st_after = one_move::load_state(&tx, &saved_card.run_id)?;
                        move_st_after.begun = BegunState::NotBegun;
                        one_move::save_state(&tx, &move_st_after, &now)?;
                        if let Some((next_st, _)) = computed_transition {
                            driver::save_driver_state_in_tx(&tx, &next_st, &now)?;
                        } else if let Some(mut drv_st) = drv_st_opt {
                            drv_st.last_chosen_option = Some(btn.id.clone());
                            drv_st.last_partial_option = None;
                            drv_st.last_app_action = None;
                            if let Some(top) = drv_st.frames.last_mut() {
                                top.stage_id = btn.next_step.clone();
                            }
                            driver::save_driver_state_in_tx(&tx, &drv_st, &now)?;
                        }
                        // CC3: when the person answers their own `"I check it myself"` check card,
                        // record the check result in the SAME transaction as `"not checked by a
                        // second AI"` (opening an `OpenPointKind::Check` on `not_good`).
                        if saved_card.card_id.starts_with("person_check:") {
                            let good_word = saved_card
                                .buttons
                                .iter()
                                .find(|b| b.is_yes)
                                .map(|b| b.id.as_str())
                                .unwrap_or("ok");
                            let targets: Vec<String> = if saved_card.reads.is_empty() {
                                vec![saved_card.step_id.clone()]
                            } else {
                                saved_card.reads.clone()
                            };
                            for item_key in targets {
                                let live =
                                    safety::latest_version(&tx, &saved_card.run_id, &item_key)?;
                                let (ver, digest) = live
                                    .map(|s| (s.version, s.sha256))
                                    .unwrap_or((saved_card.shown_version.max(1), saved_card.shown_digest.clone()));
                                let _ = who_checks::record_check_result_in_tx(
                                    &tx,
                                    &saved_card.run_id,
                                    &item_key,
                                    &saved_card.step_id,
                                    who_checks::WhoMayCheck::PersonOnly,
                                    None,
                                    who_checks::CheckedByKind::NotCheckedBySecondAi,
                                    saved_card.work_showable,
                                    ver,
                                    &digest,
                                    ver,
                                    &digest,
                                    &btn.id,
                                    good_word,
                                    &now,
                                )?;
                            }
                        }
                        // T3 (CONTRACT lines 56 & 209): lift an active handover in the SAME write
                        // when the person answers a flow question (including one originally
                        // `by_level`).
                        orchestrator_boundary::clear_handover_on_person_answer_in_tx(
                            &tx,
                            &saved_card.run_id,
                            PersonCardKind::Question,
                        )?;
                        tx.commit()?;
                    }
                    AnswerOutcome::VoidReask { .. } => {
                        // Item 9 (CONTRACT line 100): words of ANY void answer stay an open wish
                        // (not only `no`), and `record_no_to_text` uses `shown_digest` consistently.
                        if let Some(raw_w) = raw_words_opt {
                            let wish_id = format!(
                                "void-words:{}:{}",
                                saved_card.question_id,
                                uuid::Uuid::new_v4()
                            );
                            open_wish::record_open_wish_in_tx(
                                &tx,
                                &saved_card.run_id,
                                &wish_id,
                                raw_w,
                                None,
                                false,
                                &privs,
                                &now,
                            )?;
                        }
                        if btn.is_no {
                            refusals::record_no_to_text(
                                &tx,
                                &saved_card.run_id,
                                &saved_card.question_id,
                                &saved_card.shown_digest,
                                &now,
                            )?;
                        }
                        let fresh_pts: Vec<OpenPointSnapshot> =
                            open_points::list_points(&tx, &saved_card.run_id)?
                                .into_iter()
                                .filter(|pt| pt.is_open())
                                .map(|pt| OpenPointSnapshot {
                                    point_id: pt.point_id,
                                    kind: pt.kind,
                                    version: pt.subject_version,
                                })
                                .collect();
                        let new_card_id = reopen_card_with_fresh_snapshot_in_tx(
                            &tx,
                            &saved_card,
                            live_snap_opt,
                            &fresh_pts,
                            &privs,
                            &now,
                        )?;
                        tx.commit()?;
                        new_card_id_opt = Some(new_card_id);
                    }
                    _ => {}
                }

                let (status, message) = match &out {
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
                let mut resp = json!({
                    "run_id": saved_card.run_id,
                    "card_id": saved_card.card_id,
                    "question_id": saved_card.question_id,
                    "status": status,
                    "message": message,
                });
                if let Some(ncid) = new_card_id_opt {
                    resp["new_card_id"] = json!(ncid);
                }
                Ok(resp)
            })
        })
    }

    /// `blocks_v1.list`: lists local `blocks.v1` runs and their recovery/display status.
    /// `blocks_v1.list` scoped strictly to `active_account` (CC8): fails closed when signed out
    /// (`None`/blank) or when a run has no recorded account owner, returning only runs owned by
    /// `active_account` along with each run's `project_id`, active `open_card`, and `last_answer`.
    pub fn blocks_v1_list(&self, active_account: Option<&str>) -> Result<Value> {
        let Some(acct) = active_account.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(json!({ "runs": [] }));
        };
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT r.run_id, r.local_state, r.updated_at, m.project_id
                 FROM blocks_v1_run_recovery r
                 INNER JOIN blocks_v1_run_local_meta m ON m.run_id = r.run_id
                 WHERE m.account_id = ?1
                 ORDER BY r.updated_at DESC",
            )?;
            let raw_rows = stmt
                .query_map(params![acct], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut rows = Vec::with_capacity(raw_rows.len());
            for (run_id, state_str, updated_at, project_id) in raw_rows {
                let st = LocalRunState::from_str_checked(&state_str);
                let open_card = Self::load_latest_open_card_json(conn, &run_id)?;
                let last_answer = derive_last_answer_state(conn, &run_id)?;
                let waiting_reason: Option<String> = conn
                    .query_row(
                        "SELECT reason FROM blocks_v1_waiting_reasons WHERE run_id = ?1",
                        params![&run_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let draft_message = one_move::load_state(conn, &run_id)?.draft_message;
                let end_report = if st == LocalRunState::Ended && open_card.is_none() {
                    build_unseen_end_report_json(conn, &run_id)?
                } else {
                    None
                };
                rows.push(json!({
                    "run_id": run_id,
                    "local_state": st.as_str(),
                    "display_status": st.display_status(),
                    "updated_at": updated_at,
                    "project_id": project_id,
                    "open_card": open_card.unwrap_or(Value::Null),
                    "end_report": end_report.unwrap_or(Value::Null),
                    "last_answer": last_answer,
                    "waiting_reason": waiting_reason,
                    "draft_message": draft_message,
                }));
            }
            // Z8: list runs belonging to another account with only their ID and the generic
            // status sentence (zero cards, zero work content, zero project metadata).
            let mut other_stmt = conn.prepare(
                "SELECT r.run_id
                 FROM blocks_v1_run_recovery r
                 INNER JOIN blocks_v1_run_local_meta m ON m.run_id = r.run_id
                 WHERE m.account_id IS NOT NULL AND m.account_id != '' AND m.account_id != ?1
                   AND r.local_state != 'ended'
                 ORDER BY r.updated_at DESC",
            )?;
            let other_account_runs: Vec<Value> = other_stmt
                .query_map(params![acct], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .map(|run_id| {
                    json!({
                        "run_id": run_id,
                        "display_status": "This run belongs to another account",
                    })
                })
                .collect();
            Ok(json!({
                "runs": rows,
                "other_account_runs": other_account_runs,
            }))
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
            let (checks, checked_by) = who_checks::summarize_run_checks(conn, &p.run_id)?;
            let draft_message = one_move::load_state(conn, &p.run_id)?.draft_message;
            Ok(json!({
                "run_id": p.run_id,
                "outcome": local_state.as_str(),
                "partial_steps": partial_steps,
                "open_points": open_pts,
                "outside_changes": outside_changes,
                "checked_by": checked_by,
                "checks": checks,
                "draft_message": draft_message,
            }))
        })
    }

    /// `blocks_v1.late_no`: applies late-No semantics against the daemon's own record of the TRUE
    /// MOST RECENT answered flow question for `run_id` inside ONE atomic `IMMEDIATE` transaction
    /// under the per-run lock (items 2, 3, and 4 — CONTRACT lines 92–98).
    pub fn blocks_v1_late_no(&self, raw: Value) -> Result<Value> {
        let p: LateNoParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.late_no params: {e}"))
        })?;
        let now = now_iso();
        let privs = self.daemon_private_values();

        self.with_conn_mut(|conn| {
            global_run_locks().with_lock(&p.run_id, || -> Result<Value> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let local_state = restart_recovery::get_local_run_state(&tx, &p.run_id)?;
                let move_st = one_move::load_state(&tx, &p.run_id)?;
                if local_state != Some(LocalRunState::Open)
                    || move_st.stopped_by_person
                    || move_st.late_no_stop_pressed
                {
                    return Ok(json!({
                        "run_id": p.run_id,
                        "outcome": "run_not_open",
                    }));
                }
                let Some(last_card) = load_last_answered_flow_card(&tx, &p.run_id)? else {
                    return Ok(json!({
                        "run_id": p.run_id,
                        "outcome": "no_previous_answer",
                    }));
                };
                // Item 2 & S10 (CONTRACT line 92): ONLY the true last answer may be taken back.
                // Check `is_handover` from the stage's `"handover"` field (never option name!).
                let answered_is_handover = last_card.answered_choice.as_deref().is_some_and(|ch| {
                    last_card
                        .buttons
                        .iter()
                        .any(|b| b.id == ch && b.is_handover)
                });
                if last_card.answered_is_no || answered_is_handover {
                    return Ok(json!({
                        "run_id": p.run_id,
                        "last_card_id": last_card.card_id,
                        "outcome": "cannot_take_back_no_or_handover",
                        "message": "The last answer was a no or handover and cannot be taken back.",
                    }));
                }

                let current_block_num = driver::load_driver_state(&tx, &p.run_id)?
                    .map(|d| d.block_number)
                    .unwrap_or(0);
                // S1: if the last answered question belongs to an EARLIER block than the currently
                // open block, the server has already taken that block's report — even if the new
                // block's report hasn't gone out yet or an AI in the new block has started!
                let question_in_earlier_block =
                    last_card.block_number > 0 && current_block_num > last_card.block_number;
                let report_may_be_out = question_in_earlier_block
                    || move_st.report_in_flight
                    || move_st.report_had_uncertain_send
                    || move_st.report_may_be_out_block == Some(last_card.block_number)
                    || matches!(
                        move_st.begun,
                        BegunState::ReportMayHaveGoneOut { .. } | BegunState::RunAlreadyFinished
                    );

                if !report_may_be_out && matches!(move_st.begun, BegunState::NotBegun) {
                    let (outcome_str, applied_no_choice) = revert_last_answered_card_to_no_in_tx(
                        &tx,
                        &p.run_id,
                        &last_card,
                        &privs,
                        &now,
                    )?;
                    tx.commit()?;
                    let mut resp = json!({
                        "run_id": p.run_id,
                        "reopened_card_id": last_card.card_id,
                        "outcome": outcome_str,
                    });
                    if let Some(choice) = applied_no_choice {
                        resp["applied_no_choice"] = json!(choice);
                    }
                    Ok(resp)
                } else {
                    let late_card_id =
                        format!("late-no:{}:{}", p.run_id, uuid::Uuid::new_v4());
                    let late_display = json!({
                        "card_kind": "late_no",
                        "target_card_id": last_card.card_id,
                        "target_block_number": last_card.block_number,
                        "title": "Take back the last answer?",
                        "report_may_be_out": report_may_be_out,
                        "status_line": if report_may_be_out {
                            "A report may already have gone out. Stop it ends the run."
                        } else {
                            "The next step has already started. Stop it stops that step and goes back to the question with No."
                        },
                        "buttons": [
                            {
                                "id": "stop_it",
                                "label": if report_may_be_out { "Stop it — end the run" } else { "Stop it" }
                            },
                            { "id": "let_it_finish", "label": "Let it finish" },
                        ],
                    })
                    .to_string();
                    let mut st = move_st;
                    st.late_no_hold = true;
                    one_move::save_state(&tx, &st, &now)?;
                    tx.execute(
                        "UPDATE blocks_v1_open_cards
                         SET answered = 1, answered_choice = '__superseded__', answered_at = ?2
                         WHERE run_id = ?1 AND answered = 0",
                        params![p.run_id, now],
                    )?;
                    tx.execute(
                        "INSERT INTO blocks_v1_open_cards (
                            card_id, run_id, card_kind, question_id, step_id,
                            computer, flow, version, reads_json, tracked_files_json,
                            shown_version, shown_digest, shown_open_points_json, work_showable,
                            offers_tick, buttons_json, block_json, card_display_json,
                            previous_driver_state_json, settled_point_ids_json,
                            answered, answered_choice, answered_is_no, answered_by,
                            answered_words, late_no_needs_words, answered_at, created_at, block_number
                        ) VALUES (
                            ?1, ?2, 'late_no', 'late_no', 'late_no',
                            ?3, ?4, ?5, '[]', '[]', 0, '', '[]', 1, 0, '[]',
                            NULL, ?6, NULL, NULL, 0, NULL, 0, NULL, NULL, 0, NULL, ?7, ?8
                        )",
                        params![
                            late_card_id,
                            p.run_id,
                            last_card.computer,
                            last_card.flow,
                            last_card.version,
                            late_display,
                            now,
                            i64::try_from(current_block_num).unwrap_or(i64::MAX),
                        ],
                    )?;
                    tx.commit()?;
                    Ok(json!({
                        "run_id": p.run_id,
                        "card_id": late_card_id,
                        "report_may_be_out": report_may_be_out,
                        "outcome": "held_for_person_decision",
                    }))
                }
            })
        })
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

    /// Returns the path to `workflows.sqlite` so `DaemonDriverPort` can open a read-only SQLite
    /// connection for live digest calculation without re-entering `Workflows`'s write mutex.
    pub fn blocks_v1_db_path(&self) -> std::path::PathBuf {
        self.cfg.dir.join("workflows.sqlite")
    }

    /// Persists the `run_id` start record BEFORE `POST /v1/runs/start` leaves the computer (R1).
    pub fn blocks_v1_record_start_sent(
        &self,
        work_key: &str,
        flow: &str,
        run_id: &str,
    ) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            restart_recovery::record_start_sent(conn, work_key, flow, run_id, &now)?;
            restart_recovery::upsert_local_run(conn, run_id, LocalRunState::Open, &now)?;
            Ok(())
        })
    }

    /// Clears a previously recorded sent start after a clear server refusal or explicit end.
    pub fn blocks_v1_clear_sent_start(
        &self,
        work_key: &str,
        flow: &str,
        run_id: &str,
    ) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            restart_recovery::clear_sent_start(conn, work_key, flow, run_id, &now)
        })
    }

    /// Returns `true` iff `run_id` has an unresolved sent start persisted on disk.
    pub fn blocks_v1_was_start_ever_sent(&self, run_id: &str) -> Result<bool> {
        self.read(|conn| restart_recovery::was_start_ever_sent(conn, run_id))
    }

    /// Persists server-answer expectations together with optional block initialization/resume and
    /// accepted-report clearance atomically in ONE `IMMEDIATE` transaction (R1).
    pub fn blocks_v1_save_expectation_and_block(
        &self,
        exp: &PersistedRunExpectation,
        block: Option<&ServerBlock>,
        supported_piece: u32,
        clear_accepted_report: bool,
        ended: bool,
    ) -> Result<SaveExpectationBlockResult> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let tx_result = global_run_locks().with_lock(
                &exp.run_id,
                || -> Result<std::result::Result<Option<PersistedDriverState>, DriverOutcome>> {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    if ended {
                        let was_stopped = one_move::load_state(&tx, &exp.run_id)
                            .map(|m| m.stopped_by_person || m.late_no_stop_pressed)
                            .unwrap_or(false);
                        if clear_accepted_report {
                            one_move::clear_accepted_report_in_tx(&tx, &exp.run_id, &now)?;
                        }
                        let mut move_st = one_move::load_state(&tx, &exp.run_id)?;
                        // Z7 & BB8: all messages that arrived during a report that ended the run
                        // become `draft_message` in the same transaction (never auto-starts a new run).
                        let _ =
                            promote_report_messages_in_tx(&tx, &mut move_st, true, &privs, &now)?;
                        move_st.begun = BegunState::RunAlreadyFinished;
                        move_st.pending_report = None;
                        move_st.report_in_flight = false;
                        move_st.late_no_hold = false;
                        move_st.late_no_stop_pressed = false;
                        one_move::save_state(&tx, &move_st, &now)?;
                        restart_recovery::upsert_local_run_in_tx(
                            &tx,
                            &exp.run_id,
                            LocalRunState::Ended,
                            &now,
                        )?;
                        let end_outcome = if was_stopped { "stopped" } else { "done" };
                        upsert_unseen_end_report_in_tx(&tx, &exp.run_id, end_outcome, None, &now)?;
                        restart_recovery::clear_sent_start_by_run_id_in_tx(&tx, &exp.run_id, &now)?;
                        save_run_expectation_in_tx(&tx, exp, &now)?;
                        tx.commit()?;
                        return Ok(Ok(None));
                    }
                    if let Some(blk) = block {
                        match BlockDriver::init_or_resume_block_in_tx(
                            &tx,
                            supported_piece,
                            blk,
                            clear_accepted_report,
                            &now,
                        )? {
                            Ok(st) => {
                                // Z7 & BB8: promote ALL messages held during a report into open
                                // wishes atomically in the same transaction that saves the next block.
                                let mut move_st = one_move::load_state(&tx, &exp.run_id)?;
                                if promote_report_messages_in_tx(
                                    &tx,
                                    &mut move_st,
                                    false,
                                    &privs,
                                    &now,
                                )? {
                                    one_move::save_state(&tx, &move_st, &now)?;
                                }
                                restart_recovery::upsert_local_run_in_tx(
                                    &tx,
                                    &exp.run_id,
                                    LocalRunState::Open,
                                    &now,
                                )?;
                                save_run_expectation_in_tx(&tx, exp, &now)?;
                                tx.commit()?;
                                Ok(Ok(Some(st)))
                            }
                            Err(outcome) => Ok(Err(outcome)),
                        }
                    } else {
                        if clear_accepted_report {
                            one_move::clear_accepted_report_in_tx(&tx, &exp.run_id, &now)?;
                        }
                        let mut move_st = one_move::load_state(&tx, &exp.run_id)?;
                        if promote_report_messages_in_tx(&tx, &mut move_st, false, &privs, &now)? {
                            one_move::save_state(&tx, &move_st, &now)?;
                        }
                        save_run_expectation_in_tx(&tx, exp, &now)?;
                        tx.commit()?;
                        Ok(Ok(None))
                    }
                },
            )?;
            match tx_result {
                Ok(st_opt) => Ok(Ok(st_opt)),
                Err(outcome) => {
                    let card_id = if let Some(blk) = block {
                        persist_app_card_for_outcome(conn, blk, &outcome, &[], &privs, true, &now)?
                    } else {
                        None
                    };
                    Ok(Err((outcome, card_id)))
                }
            }
        })
    }

    /// Loads durable server-answer expectations for `run_id`, if any.
    pub fn blocks_v1_load_expectation(
        &self,
        run_id: &str,
    ) -> Result<Option<PersistedRunExpectation>> {
        self.read(|conn| load_run_expectation(conn, run_id))
    }

    /// Loads current `RunMoveState` for `run_id`.
    pub fn blocks_v1_load_move_state(&self, run_id: &str) -> Result<one_move::RunMoveState> {
        self.read(|conn| one_move::load_state(conn, run_id))
    }

    /// Marks the saved report as in flight BEFORE sending it over HTTP.
    pub fn blocks_v1_mark_report_in_flight(
        &self,
        run_id: &str,
        block_id: &str,
    ) -> Result<Option<String>> {
        let now = now_iso();
        self.with_conn_mut(|conn| one_move::mark_report_in_flight(conn, run_id, block_id, &now))
    }

    /// Marks an uncertain send (dropped connection / timeout) so a later refusal never reverts.
    pub fn blocks_v1_on_report_uncertain_reply(&self, run_id: &str) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            let _ = one_move::mark_report_uncertain_send(conn, run_id, &now)?;
            Ok(())
        })
    }

    /// Handles a clear refusal of a report (4xx other than 409, or 401/403/426) atomically with
    /// late-no card rewriting (R5/R6) and promotion of all report-time messages into open wishes
    /// in ONE `IMMEDIATE` transaction (BB8).
    pub fn blocks_v1_on_report_clearly_refused(&self, run_id: &str) -> Result<()> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            global_run_locks().with_lock(run_id, || {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut move_st = one_move::on_report_clearly_refused_in_tx(&tx, run_id, &now)?;
                if promote_report_messages_in_tx(&tx, &mut move_st, false, &privs, &now)? {
                    one_move::save_state(&tx, &move_st, &now)?;
                }
                tx.commit()?;
                Ok(())
            })
        })
    }

    /// Marks `run_id` ended after `POST /v1/runs/end` is accepted, promoting any queued
    /// report-time messages to `draft_message` in the SAME transaction (BB8).
    pub fn blocks_v1_on_end_accepted(&self, run_id: &str) -> Result<()> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            global_run_locks().with_lock(run_id, || {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut move_st = one_move::load_state(&tx, run_id)?;
                let _ = promote_report_messages_in_tx(&tx, &mut move_st, true, &privs, &now)?;
                move_st.begun = BegunState::RunAlreadyFinished;
                move_st.pending_report = None;
                move_st.report_in_flight = false;
                move_st.late_no_hold = false;
                move_st.late_no_stop_pressed = false;
                one_move::save_state(&tx, &move_st, &now)?;
                restart_recovery::upsert_local_run_in_tx(&tx, run_id, LocalRunState::Ended, &now)?;
                upsert_unseen_end_report_in_tx(&tx, run_id, "stopped", None, &now)?;
                restart_recovery::clear_sent_start_by_run_id_in_tx(&tx, run_id, &now)?;
                tx.execute(
                    "DELETE FROM blocks_v1_held_ai_results WHERE run_id = ?1",
                    params![run_id],
                )?;
                tx.execute(
                    "DELETE FROM blocks_v1_waiting_reasons WHERE run_id = ?1",
                    params![run_id],
                )?;
                tx.execute(
                    "DELETE FROM blocks_v1_step_excluded_ais WHERE run_id = ?1",
                    params![run_id],
                )?;
                tx.commit()?;
                Ok(())
            })
        })
    }

    /// Persists a `run_refused` card specifically for a refused `POST /v1/runs/end` (BB5) using a
    /// plain sentence in `status_line` and placing the raw server `code` under `more` (Details).
    pub fn blocks_v1_record_end_refused_card_for_code(
        &self,
        run_id: &str,
        computer: &str,
        flow: &str,
        version: &str,
        code: &str,
        block_json: Option<String>,
    ) -> Result<String> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let reason =
                "The server refused to end this run. The server may not know the run ended here.";
            if restart_recovery::get_local_run_state(conn, run_id)?.is_none() {
                restart_recovery::upsert_local_run(conn, run_id, LocalRunState::Open, &now)?;
            }
            let card_id = format!("app:{run_id}:run_refused:{}", uuid::Uuid::new_v4());
            let display = json!({
                "card_kind": "run_refused",
                "refusal_code": code,
                "title": "Run end refused",
                "status_line": reason,
                "reason": reason,
                "more": format!("Details: {code}"),
                "end_refused": true,
                "buttons": [{
                    "id": "end_the_run",
                    "label": "End the run",
                    "app_word": "End the run",
                    "is_yes": false,
                    "is_no": true,
                    "takes_words": "none"
                }]
            });
            persist_open_card_on_conn(
                conn,
                OpenCardSpec {
                    card_id: card_id.clone(),
                    run_id: run_id.to_owned(),
                    card_kind: "run_refused".to_owned(),
                    question_id: "run_refused".to_owned(),
                    step_id: "run".to_owned(),
                    computer: computer.to_owned(),
                    flow: flow.to_owned(),
                    version: version.to_owned(),
                    reads: Vec::new(),
                    tracked_files: Vec::new(),
                    work_showable: true,
                    offers_tick: false,
                    buttons: Vec::new(),
                    block_json,
                    card_display_json: Some(display.to_string()),
                },
                &privs,
                &now,
            )?;
            Ok(card_id)
        })
    }

    /// Persists a `run_refused` card specifically for a refused `POST /v1/runs/end` (BB5),
    /// tagging `"end_refused": true` and offering ONLY `"end_the_run"` so the person's explicit
    /// click can end the run locally while ordinary report refusals still require `/end`.
    pub fn blocks_v1_record_end_refused_card(
        &self,
        run_id: &str,
        computer: &str,
        flow: &str,
        version: &str,
        reason: &str,
        block_json: Option<String>,
    ) -> Result<String> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let cleaned_reason = safety::scan_and_clean(reason, &privs)
                .map(|c| c.text)
                .unwrap_or_else(|_| {
                    "The server refused to end this run. The server may not know the run ended here."
                        .to_owned()
                });
            if restart_recovery::get_local_run_state(conn, run_id)?.is_none() {
                restart_recovery::upsert_local_run(conn, run_id, LocalRunState::Open, &now)?;
            }
            let card_id = format!("app:{run_id}:run_refused:{}", uuid::Uuid::new_v4());
            let display = json!({
                "card_kind": "run_refused",
                "title": "Run end refused",
                "status_line": cleaned_reason,
                "reason": cleaned_reason,
                "end_refused": true,
                "buttons": [{
                    "id": "end_the_run",
                    "label": "End the run",
                    "app_word": "End the run",
                    "is_yes": false,
                    "is_no": true,
                    "takes_words": "none"
                }]
            });
            persist_open_card_on_conn(
                conn,
                OpenCardSpec {
                    card_id: card_id.clone(),
                    run_id: run_id.to_owned(),
                    card_kind: "run_refused".to_owned(),
                    question_id: "run_refused".to_owned(),
                    step_id: "run".to_owned(),
                    computer: computer.to_owned(),
                    flow: flow.to_owned(),
                    version: version.to_owned(),
                    reads: Vec::new(),
                    tracked_files: Vec::new(),
                    work_showable: true,
                    offers_tick: false,
                    buttons: Vec::new(),
                    block_json,
                    card_display_json: Some(display.to_string()),
                },
                &privs,
                &now,
            )?;
            Ok(card_id)
        })
    }

    /// Maps each server refusal code of CONTRACT 628-642 to its plain person-facing sentence
    /// (zero raw snake_case codes in the main sentence; the code itself is shown under Details),
    /// whether `"Try again"` may be offered, and whether `"End the run"` may close locally if
    /// `/end` cannot reach the run (X12).
    pub fn blocks_v1_refusal_card_copy(code: &str) -> (String, bool, bool) {
        match code {
            "other_computer" => (
                "This run belongs to another computer. You can view saved work or end the run here."
                    .to_owned(),
                false,
                false,
            ),
            "unknown_run" => (
                "The server does not recognize this run. Saved work stays on this computer; you can end the run here."
                    .to_owned(),
                false,
                true,
            ),
            "no_block_version" => (
                "The server does not have this version of the flow. Saved work stays on this computer."
                    .to_owned(),
                false,
                false,
            ),
            "withdrawn" => (
                "This flow has been withdrawn. Saved work stays on this computer."
                    .to_owned(),
                false,
                false,
            ),
            "other_form_version" => (
                "This flow uses another form version that this copy of Tamma Desktop cannot run. Please update Tamma Desktop."
                    .to_owned(),
                false,
                false,
            ),
            "not_built_yet" => (
                "This flow uses a feature that this copy of Tamma Desktop does not support yet."
                    .to_owned(),
                false,
                false,
            ),
            "unknown_field" => (
                "The server did not understand one of the fields sent for this run."
                    .to_owned(),
                false,
                false,
            ),
            "invalid_state" => (
                "The server could not accept the current state of this run."
                    .to_owned(),
                false,
                false,
            ),
            "invalid_result" => (
                "The server could not accept the result reported for this step."
                    .to_owned(),
                false,
                false,
            ),
            "legacy_fallback" => (
                "The server does not run this flow in the new step format yet."
                    .to_owned(),
                false,
                false,
            ),
            _ => (
                "The server refused this step. Saved work stays on this computer."
                    .to_owned(),
                true,
                false,
            ),
        }
    }

    /// Persists a `run_refused` card tailored to a specific server refusal `code` (X12).
    pub fn blocks_v1_record_refusal_card_for_code(
        &self,
        run_id: &str,
        computer: &str,
        flow: &str,
        version: &str,
        code: &str,
        block_json: Option<String>,
    ) -> Result<String> {
        let (sentence, allow_try_again, allow_local_end) = Self::blocks_v1_refusal_card_copy(code);
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let cleaned_reason = safety::scan_and_clean(&sentence, &privs)
                .map(|c| c.text)
                .unwrap_or_else(|_| "The server refused this step.".to_owned());
            if restart_recovery::get_local_run_state(conn, run_id)?.is_none() {
                restart_recovery::upsert_local_run(conn, run_id, LocalRunState::Open, &now)?;
            }
            let card_id = format!("app:{run_id}:run_refused:{}", uuid::Uuid::new_v4());
            let mut buttons = Vec::new();
            if allow_try_again && block_json.is_some() {
                buttons.push(json!({
                    "id": "try_again",
                    "label": "Try again",
                    "app_word": "Try again",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none"
                }));
            }
            buttons.push(json!({
                "id": "end_the_run",
                "label": "End the run",
                "app_word": "End the run",
                "is_yes": false,
                "is_no": true,
                "takes_words": "none"
            }));
            let details_text = format!("Details: {code}");
            let display = json!({
                "card_kind": "run_refused",
                "refusal_code": code,
                "title": "Run refused",
                "status_line": cleaned_reason,
                "reason": cleaned_reason,
                "more": details_text,
                "end_refused": allow_local_end,
                "buttons": buttons
            });
            persist_open_card_on_conn(
                conn,
                OpenCardSpec {
                    card_id: card_id.clone(),
                    run_id: run_id.to_owned(),
                    card_kind: "run_refused".to_owned(),
                    question_id: "run_refused".to_owned(),
                    step_id: "run".to_owned(),
                    computer: computer.to_owned(),
                    flow: flow.to_owned(),
                    version: version.to_owned(),
                    reads: Vec::new(),
                    tracked_files: Vec::new(),
                    work_showable: true,
                    offers_tick: false,
                    buttons: Vec::new(),
                    block_json,
                    card_display_json: Some(display.to_string()),
                },
                &privs,
                &now,
            )?;
            Ok(card_id)
        })
    }

    /// Persists a visible `run_refused` card so server/step refusals are never silent (U8).
    pub fn blocks_v1_record_refusal_card(
        &self,
        run_id: &str,
        computer: &str,
        flow: &str,
        version: &str,
        reason: &str,
        block_json: Option<String>,
    ) -> Result<String> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let cleaned_reason = safety::scan_and_clean(reason, &privs)
                .map(|c| c.text)
                .unwrap_or_else(|_| "The server refused this step.".to_owned());
            // X3: ensure the run is registered locally so `"try_again"` and `"end_the_run"` on
            // the refusal card work even if the server refused `/runs/start`.
            if restart_recovery::get_local_run_state(conn, run_id)?.is_none() {
                restart_recovery::upsert_local_run(conn, run_id, LocalRunState::Open, &now)?;
            }
            let card_id = format!("app:{run_id}:run_refused:{}", uuid::Uuid::new_v4());
            // X3: only offer `"try_again"` when the run already has a block to resume; a refused
            // `/runs/start` has no block, so offer only `"end_the_run"` (never a dead button).
            let mut buttons = Vec::new();
            if block_json.is_some() {
                buttons.push(json!({
                    "id": "try_again",
                    "label": "Try again",
                    "app_word": "Try again",
                    "is_yes": false,
                    "is_no": false,
                    "takes_words": "none"
                }));
            }
            buttons.push(json!({
                "id": "end_the_run",
                "label": "End the run",
                "app_word": "End the run",
                "is_yes": false,
                "is_no": true,
                "takes_words": "none"
            }));
            let display = json!({
                "card_kind": "run_refused",
                "title": "Run refused",
                "status_line": cleaned_reason,
                "reason": cleaned_reason,
                "buttons": buttons
            });
            persist_open_card_on_conn(
                conn,
                OpenCardSpec {
                    card_id: card_id.clone(),
                    run_id: run_id.to_owned(),
                    card_kind: "run_refused".to_owned(),
                    question_id: "run_refused".to_owned(),
                    step_id: "run".to_owned(),
                    computer: computer.to_owned(),
                    flow: flow.to_owned(),
                    version: version.to_owned(),
                    reads: Vec::new(),
                    tracked_files: Vec::new(),
                    work_showable: true,
                    offers_tick: false,
                    buttons: Vec::new(),
                    block_json,
                    card_display_json: Some(display.to_string()),
                },
                &privs,
                &now,
            )?;
            Ok(card_id)
        })
    }

    /// Marks a broken-form run for `SendEnd` (so the server is told) and persists a visible
    /// `broken_form_ended` card (U8).
    pub fn blocks_v1_mark_broken_form_ended(
        &self,
        run_id: &str,
        computer: &str,
        flow: &str,
        version: &str,
        reason: &str,
    ) -> Result<String> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let _ = one_move::record_person_stop(conn, run_id, &now)?;
            // Z6: register the run locally so clicking "End the run" on the broken-form card
            // succeeds even when `/runs/start` produced the invalid block, and clear any pending
            // sent start so the caretaker never retries a broken start.
            if restart_recovery::get_local_run_state(conn, run_id)?.is_none() {
                restart_recovery::upsert_local_run(conn, run_id, LocalRunState::Open, &now)?;
            }
            // BB11: persist a minimal run expectation if none exists yet (e.g. broken form on
            // `/runs/start`) so subsequent caretaker sweeps always retry `POST /v1/runs/end`.
            if load_run_expectation(conn, run_id)?.is_none() {
                let minimal_exp = PersistedRunExpectation {
                    run_id: run_id.to_owned(),
                    computer: computer.to_owned(),
                    flow: flow.to_owned(),
                    version: version.to_owned(),
                    current_block_json: None,
                    reported_block_routes_json: None,
                    run_inputs_json: "{}".to_owned(),
                    reported_state_json: "{}".to_owned(),
                    exhausted_outer_counters_json: "[]".to_owned(),
                    last_server_fingerprint: None,
                };
                save_run_expectation_in_tx(conn, &minimal_exp, &now)?;
            }
            restart_recovery::clear_sent_start_by_run_id_in_tx(conn, run_id, &now)?;
            conn.execute(
                "DELETE FROM blocks_v1_held_ai_results WHERE run_id = ?1",
                params![run_id],
            )?;
            conn.execute(
                "DELETE FROM blocks_v1_waiting_reasons WHERE run_id = ?1",
                params![run_id],
            )?;
            conn.execute(
                "DELETE FROM blocks_v1_step_excluded_ais WHERE run_id = ?1",
                params![run_id],
            )?;
            let cleaned_reason = safety::scan_and_clean(reason, &privs)
                .map(|c| c.text)
                .unwrap_or_else(|_| "The flow block could not be read and the run ended.".to_owned());
            let card_id = format!("app:{run_id}:broken_form_ended:{}", uuid::Uuid::new_v4());
            let display = json!({
                "card_kind": "broken_form_ended",
                "title": "Run stopped (invalid flow block)",
                "status_line": cleaned_reason,
                "reason": cleaned_reason,
                "buttons": [
                    { "id": "end_the_run", "label": "End the run", "app_word": "End the run", "is_yes": false, "is_no": true, "takes_words": "none" }
                ]
            });
            persist_open_card_on_conn(
                conn,
                OpenCardSpec {
                    card_id: card_id.clone(),
                    run_id: run_id.to_owned(),
                    card_kind: "broken_form_ended".to_owned(),
                    question_id: "broken_form_ended".to_owned(),
                    step_id: "run".to_owned(),
                    computer: computer.to_owned(),
                    flow: flow.to_owned(),
                    version: version.to_owned(),
                    reads: Vec::new(),
                    tracked_files: Vec::new(),
                    work_showable: true,
                    offers_tick: false,
                    buttons: Vec::new(),
                    block_json: None,
                    card_display_json: Some(display.to_string()),
                },
                &privs,
                &now,
            )?;
            Ok(card_id)
        })
    }

    /// Durably records a sent start with its serialized request JSON (U6), returning an existing
    /// unresolved `run_id` if `(work_key, flow)` already has a pending start.
    pub fn blocks_v1_record_start_sent_with_request(
        &self,
        work_key: &str,
        flow: &str,
        run_id: &str,
        request_json: Option<&str>,
    ) -> Result<String> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            restart_recovery::record_start_sent_with_request(
                conn,
                work_key,
                flow,
                run_id,
                request_json,
                &now,
            )
        })
    }

    /// Durably records a sent start with its serialized request JSON scoped to `account_id`
    /// (U6 & BB10), so a pending start of another account never blocks this account's start.
    pub fn blocks_v1_record_start_sent_with_request_for_account(
        &self,
        work_key: &str,
        flow: &str,
        account_id: Option<&str>,
        run_id: &str,
        request_json: Option<&str>,
    ) -> Result<String> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            restart_recovery::record_start_sent_with_request_for_account(
                conn,
                work_key,
                flow,
                account_id,
                run_id,
                request_json,
                &now,
            )
        })
    }

    /// Looks up an unresolved sent start for `(work_key, flow)` without mutating state (U6).
    pub fn blocks_v1_find_pending_sent_start(
        &self,
        work_key: &str,
        flow: &str,
    ) -> Result<Option<restart_recovery::PendingSentStart>> {
        self.read(|conn| restart_recovery::find_pending_sent_start(conn, work_key, flow))
    }

    /// Looks up an unresolved sent start for `(work_key, flow)` scoped to `account_id` (Z5 & BB10)
    /// so a second signed-in account never adopts or is blocked by the first account's pending start.
    pub fn blocks_v1_find_pending_sent_start_for_account(
        &self,
        work_key: &str,
        flow: &str,
        account_id: Option<&str>,
    ) -> Result<Option<restart_recovery::PendingSentStart>> {
        let acct = account_id.map(str::trim).unwrap_or("");
        self.read(|conn| {
            let row = conn
                .query_row(
                    "SELECT s.work_key, s.flow, s.run_id, s.request_json
                     FROM blocks_v1_sent_starts s
                     WHERE s.work_key = ?1 AND s.flow = ?2 AND s.cleared = 0
                       AND (
                           s.account_id = ?3
                           OR (
                               s.account_id = ''
                               AND EXISTS (
                                   SELECT 1 FROM blocks_v1_run_local_meta m
                                   WHERE m.run_id = s.run_id AND m.account_id = ?3
                               )
                           )
                       )
                       AND NOT EXISTS (
                           SELECT 1 FROM blocks_v1_run_expectations e
                           WHERE e.run_id = s.run_id AND e.current_block_json IS NOT NULL
                       )",
                    params![work_key, flow, acct],
                    |r| {
                        Ok(restart_recovery::PendingSentStart {
                            work_key: r.get(0)?,
                            flow: r.get(1)?,
                            run_id: r.get(2)?,
                            request_json: r.get(3)?,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    /// Lists unresolved sent starts that have not yet reached `blocks_v1_run_recovery` (U6).
    pub fn blocks_v1_list_pending_sent_starts(
        &self,
    ) -> Result<Vec<restart_recovery::PendingSentStart>> {
        self.read(restart_recovery::list_pending_sent_starts)
    }

    /// Lists all non-ended `run_id`s in `blocks_v1_run_recovery` for the caretaker (U3).
    pub fn blocks_v1_list_open_run_ids(&self) -> Result<Vec<String>> {
        self.read(restart_recovery::list_open_run_ids)
    }

    /// Persists a `where_block_mismatch` card without auto-ending the run (R2/R12).
    pub fn blocks_v1_record_where_mismatch(
        &self,
        run_id: &str,
        computer: &str,
        flow: &str,
        version: &str,
        reason: &str,
        block_json: Option<String>,
    ) -> Result<String> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            // Z6: register the run locally so the mismatch card's buttons work even when the
            // mismatch occurred on `/runs/start`.
            if restart_recovery::get_local_run_state(conn, run_id)?.is_none() {
                restart_recovery::upsert_local_run(conn, run_id, LocalRunState::Open, &now)?;
            }
            persist_where_mismatch_card(
                conn, run_id, computer, flow, version, reason, block_json, &privs, &now,
            )
        })
    }

    /// Records that a step of `run_id` explicitly deleted `file_path` (T2).
    pub fn blocks_v1_record_deleted_file(
        &self,
        run_id: &str,
        step_id: &str,
        file_path: &str,
    ) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| record_run_deleted_file(conn, run_id, step_id, file_path, &now))
    }

    /// Lists file paths recorded as deleted by steps of `run_id` so subsequent cards keep them
    /// in `tracked_files` and display `"deleted"` with a `yes` button (U1/T2).
    pub fn blocks_v1_list_deleted_files(&self, run_id: &str) -> Result<Vec<String>> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT file_path FROM blocks_v1_deleted_files
                 WHERE run_id = ?1
                 ORDER BY file_path ASC",
            )?;
            let rows = stmt.query_map(params![run_id], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Records the pre-run baseline state of `file_path` for `run_id` ONCE (T5).
    pub fn blocks_v1_record_file_baseline(
        &self,
        run_id: &str,
        file_path: &str,
        existed: bool,
        baseline_text: Option<&str>,
    ) -> Result<()> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            record_file_baseline(
                conn,
                run_id,
                file_path,
                existed,
                baseline_text,
                &privs,
                &now,
            )
        })
    }

    /// Captures pre-run baselines from disk ONCE before the first step of `run_id` (V1, V2, V3,
    /// W4, W12). Performs all directory scanning and file reads OUTSIDE the SQLite store lock so
    /// slow or large folders never block Stop or other IPC calls, then commits atomically under
    /// `BEGIN IMMEDIATE`. Once sealed in `blocks_v1_baseline_seals`, subsequent ticks NEVER take
    /// new baselines so files created or edited by an AI step are never recorded as "before".
    pub fn blocks_v1_capture_file_baselines_once(
        &self,
        run_id: &str,
        folder_root: Option<&Path>,
        tracked_files: &[String],
    ) -> Result<()> {
        // Fast path: already sealed -> zero disk I/O.
        let already_sealed = self.read(|conn| Ok(load_baseline_seal(conn, run_id)?.is_some()))?;
        if already_sealed {
            return Ok(());
        }

        // W12: perform ALL folder scanning and file reads OUTSIDE the store lock!
        let mut paths: std::collections::BTreeSet<String> = tracked_files.iter().cloned().collect();
        let mut folder_scanned = false;
        if let Some(root) = folder_root {
            if root.is_dir() {
                let (scanned, complete) =
                    collect_run_folder_files_git_aware(root, MAX_FOLDER_SCAN_FILES);
                folder_scanned = complete;
                for p in scanned {
                    paths.insert(p);
                }
            }
        }
        struct PreReadBaseline {
            file_path: String,
            existed: bool,
            raw_sha256: Option<String>,
            text_opt: Option<String>,
        }
        let mut pre_read: Vec<PreReadBaseline> = Vec::with_capacity(paths.len());
        for file_path in &paths {
            match std::fs::symlink_metadata(Path::new(file_path)) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    match std::fs::read_link(Path::new(file_path)) {
                        Ok(target) => {
                            let target_str = target.to_string_lossy().into_owned();
                            let raw_tag = format!("symlink:{target_str}");
                            let sha = safety::sha256_hex(raw_tag.as_bytes());
                            pre_read.push(PreReadBaseline {
                                file_path: file_path.clone(),
                                existed: true,
                                raw_sha256: Some(sha),
                                text_opt: Some(target_str),
                            });
                        }
                        Err(_) => {
                            folder_scanned = false;
                        }
                    }
                }
                Ok(meta) if meta.file_type().is_file() => {
                    match std::fs::read(Path::new(file_path)) {
                        Ok(bytes) => {
                            let sha = safety::sha256_hex(&bytes);
                            let text_opt = if bytes.len() <= MAX_SHOWABLE_FILE_BYTES {
                                std::str::from_utf8(&bytes).ok().map(str::to_owned)
                            } else {
                                None
                            };
                            pre_read.push(PreReadBaseline {
                                file_path: file_path.clone(),
                                existed: true,
                                raw_sha256: Some(sha),
                                text_opt,
                            });
                        }
                        Err(_) => {
                            folder_scanned = false;
                        }
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    pre_read.push(PreReadBaseline {
                        file_path: file_path.clone(),
                        existed: false,
                        raw_sha256: None,
                        text_opt: None,
                    });
                }
                Err(_) => {
                    folder_scanned = false;
                }
            }
        }

        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            global_run_locks().with_lock(run_id, || -> Result<()> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if load_baseline_seal(&tx, run_id)?.is_some() {
                    return Ok(());
                }
                for item in &pre_read {
                    if load_file_baseline(&tx, run_id, &item.file_path)?.is_some() {
                        continue;
                    }
                    record_file_baseline_with_hash_in_tx(
                        &tx,
                        run_id,
                        &item.file_path,
                        item.existed,
                        item.raw_sha256.as_deref(),
                        item.text_opt.as_deref(),
                        &privs,
                        &now,
                    )?;
                }
                tx.execute(
                    "INSERT OR IGNORE INTO blocks_v1_baseline_seals (
                        run_id, folder_scanned, sealed_at
                    ) VALUES (?1, ?2, ?3)",
                    params![run_id, i64::from(folder_scanned), now],
                )?;
                tx.commit()?;
                Ok(())
            })
        })
    }

    /// Backwards-compatible wrapper that seals baselines for `tracked_files` once before step 1.
    pub fn blocks_v1_capture_file_baselines_if_missing(
        &self,
        run_id: &str,
        tracked_files: &[String],
    ) -> Result<()> {
        self.blocks_v1_capture_file_baselines_once(run_id, None, tracked_files)
    }

    /// Persists the OS process ID and start time for an active AI start row (U1/U4/W10).
    pub fn blocks_v1_record_ai_start_process(
        &self,
        start_id: &str,
        pid: u32,
        start_time: u64,
    ) -> Result<()> {
        self.with_conn_mut(|conn| {
            super::pre_start::record_ai_start_process(conn, start_id, pid, start_time)
        })
    }

    /// Marks an AI start row finished (used by W10 after stopping an AI whose process record
    /// could not be saved and confirming its process group is gone).
    pub fn blocks_v1_mark_ai_start_finished(&self, start_id: &str) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| super::pre_start::mark_ai_start_finished(conn, start_id, &now))
    }

    /// Checks whether every unfinished AI start for `run_id` is confirmed gone using `control`
    /// (both PID and start time), marking confirmed-gone rows finished (U4).
    /// Checks whether any unfinished AI start for `run_id` is confirmed gone (U4/CC6).
    ///
    /// If there are no unfinished AI starts, returns `Ok(true)`. Otherwise, an unfinished AI start
    /// NEVER auto-closes on a background sweep or restart by itself; only after the person
    /// explicitly clicks `"look_again"` on `old_ai_running` do we verify the OS process and close
    /// the start if confirmed gone.
    pub fn blocks_v1_confirm_old_ai_gone(
        &self,
        run_id: &str,
        control: &dyn crate::processes::ProcessControl,
    ) -> Result<bool> {
        let now = now_iso();
        let pending = self.blocks_v1_pending_card_actions(run_id)?;
        let look_again_action = pending
            .into_iter()
            .find(|a| a.card_kind == "old_ai_running" && a.action == "look_again");
        let confirmed = self.with_conn_mut(|conn| {
            let unfinished = super::pre_start::list_unfinished_ai_starts(conn, run_id)?;
            if unfinished.is_empty() {
                return Ok(true);
            }
            if look_again_action.is_none() {
                return Ok(false);
            }
            super::pre_start::check_unfinished_ai_starts_gone(conn, run_id, control, &now)
        })?;
        if let Some(act) = look_again_action {
            let _ = self.blocks_v1_consume_card_action(&act.action_id);
        }
        Ok(confirmed)
    }

    /// OS-backed helper for [`Self::blocks_v1_confirm_old_ai_gone`] using `OsProcesses` (U4).
    pub fn blocks_v1_confirm_old_ai_gone_os(&self, run_id: &str) -> Result<bool> {
        self.blocks_v1_confirm_old_ai_gone(run_id, &crate::processes::OsProcesses)
    }

    /// Returns distinct account IDs that previously authored `step_id` in `run_id` (U1 check
    /// independence).
    pub fn blocks_v1_step_authors(&self, run_id: &str, step_id: &str) -> Result<Vec<String>> {
        self.read(|conn| super::pre_start::list_step_author_accounts(conn, run_id, step_id))
    }

    /// Phase 1 of an interactive step (U2): holds the SQLite lock ONLY long enough to run
    /// non-AI steps OR prepare an AI step (persisting `blocks_v1_ai_starts` + `AiStartWritten`
    /// and scrubbing the brief). Returns `PreparedBlockStep::RunAi(prepared)` when the caller
    /// must release the lock, execute the AI on its own thread, and then call
    /// [`Self::blocks_v1_finish_ai_step`].
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_v1_prepare_step<P: driver::DriverPort>(
        &self,
        block: &ServerBlock,
        port: &mut P,
        tracked_files: &[String],
        supported_piece: u32,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
    ) -> Result<PreparedBlockStep> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let drv = BlockDriver::with_piece(conn, supported_piece);
            Self::blocks_v1_prepare_step_with_driver(
                drv,
                block,
                port,
                tracked_files,
                &privs,
                where_checked_this_session,
                old_ai_confirmed_gone,
                &now,
            )
        })
    }

    /// Test-only variant of [`Self::blocks_v1_prepare_step`] accepting [`super::runner::RunnerFaults`]
    /// for rule-removal mutation verification (V7).
    #[cfg(any(test, feature = "test-fixtures"))]
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_v1_prepare_step_with_faults<P: driver::DriverPort>(
        &self,
        block: &ServerBlock,
        port: &mut P,
        tracked_files: &[String],
        supported_piece: u32,
        faults: super::runner::RunnerFaults,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
    ) -> Result<PreparedBlockStep> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let drv = BlockDriver::with_piece_and_faults(conn, supported_piece, faults);
            Self::blocks_v1_prepare_step_with_driver(
                drv,
                block,
                port,
                tracked_files,
                &privs,
                where_checked_this_session,
                old_ai_confirmed_gone,
                &now,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn blocks_v1_prepare_step_with_driver<P: driver::DriverPort>(
        mut drv: BlockDriver<'_>,
        block: &ServerBlock,
        port: &mut P,
        tracked_files: &[String],
        privs: &[String],
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<PreparedBlockStep> {
        let mut st = match drv.init_or_resume_block(block, now)? {
            Ok(s) => s,
            Err(outcome) => {
                let conn = drv.into_conn();
                let cid = persist_app_card_for_outcome(
                    conn,
                    block,
                    &outcome,
                    tracked_files,
                    privs,
                    true,
                    now,
                )?;
                return Ok(PreparedBlockStep::Completed(outcome, cid));
            }
        };
        match drv.prepare_step_interactive(
            block,
            &mut st,
            port,
            tracked_files,
            privs,
            restart_recovery::ServerCapabilitiesState::KnownWithBlocksV1,
            where_checked_this_session,
            old_ai_confirmed_gone,
            now,
        )? {
            driver::PreparedStepOutcome::RunAi(prepared) => Ok(PreparedBlockStep::RunAi(prepared)),
            driver::PreparedStepOutcome::Completed(outcome) => {
                let conn = drv.into_conn();
                let work_showable = match &outcome {
                    DriverOutcome::NeedsFailedStepCard { .. } => {
                        compute_live_work_from_store_and_disk(
                            conn,
                            &block.run_id,
                            &[],
                            tracked_files,
                        )?
                        .is_some()
                    }
                    _ => true,
                };
                let cid = persist_app_card_for_outcome(
                    conn,
                    block,
                    &outcome,
                    tracked_files,
                    privs,
                    work_showable,
                    now,
                )?;
                Ok(PreparedBlockStep::Completed(outcome, cid))
            }
        }
    }

    /// Phase 3 of an AI step (U2): re-acquires the SQLite lock briefly to verify the run was not
    /// stopped/withdrawn/moved while the AI ran, commits the reply atomically, and persists any
    /// resulting app card.
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_v1_finish_ai_step(
        &self,
        block: &ServerBlock,
        prepared: &driver::PreparedAiStep,
        reply: super::runner::AiStepReply,
        chosen_opt: Option<String>,
        author_record: Option<super::who_checks::AuthorRecord>,
        tracked_files: &[String],
        supported_piece: u32,
    ) -> Result<(DriverOutcome, Option<String>)> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let drv = BlockDriver::with_piece(conn, supported_piece);
            Self::blocks_v1_finish_ai_step_with_driver(
                drv,
                block,
                prepared,
                reply,
                chosen_opt,
                author_record,
                tracked_files,
                &privs,
                &now,
                false,
            )
        })
    }

    /// Test-only variant of [`Self::blocks_v1_finish_ai_step`] accepting
    /// [`super::runner::RunnerFaults`] for rule-removal mutation verification (V7).
    #[cfg(any(test, feature = "test-fixtures"))]
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_v1_finish_ai_step_with_faults(
        &self,
        block: &ServerBlock,
        prepared: &driver::PreparedAiStep,
        reply: super::runner::AiStepReply,
        chosen_opt: Option<String>,
        author_record: Option<super::who_checks::AuthorRecord>,
        tracked_files: &[String],
        supported_piece: u32,
        faults: super::runner::RunnerFaults,
    ) -> Result<(DriverOutcome, Option<String>)> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let drv = BlockDriver::with_piece_and_faults(conn, supported_piece, faults);
            Self::blocks_v1_finish_ai_step_with_driver(
                drv,
                block,
                prepared,
                reply,
                chosen_opt,
                author_record,
                tracked_files,
                &privs,
                &now,
                faults.split_driver_state_write,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn blocks_v1_finish_ai_step_with_driver(
        mut drv: BlockDriver<'_>,
        block: &ServerBlock,
        prepared: &driver::PreparedAiStep,
        reply: super::runner::AiStepReply,
        chosen_opt: Option<String>,
        author_record: Option<super::who_checks::AuthorRecord>,
        tracked_files: &[String],
        privs: &[String],
        now: &str,
        split_driver_state_write: bool,
    ) -> Result<(DriverOutcome, Option<String>)> {
        let reply_text_fallback = match &reply {
            super::runner::AiStepReply::Done { text, .. }
            | super::runner::AiStepReply::OnlyAPart { text }
            | super::runner::AiStepReply::Blocked { explanation: text } => Some(text.clone()),
            super::runner::AiStepReply::Failed { maybe_text }
            | super::runner::AiStepReply::Unusable { maybe_text, .. } => maybe_text.clone(),
            super::runner::AiStepReply::Waiting { reason }
            | super::runner::AiStepReply::NeedsCard { reason } => Some(reason.clone()),
        };
        let mut recovered_from_save_error = false;
        let outcome = match drv.finish_ai_step_interactive(
            block,
            prepared,
            reply,
            chosen_opt,
            author_record.as_ref(),
            privs,
            now,
        ) {
            Ok(out) => out,
            Err(err) if !split_driver_state_write => {
                // Never allow a save error on any AI reply to restart the AI on the next
                // sweep: keep the cleaned text/reason, persist the `failed_step` card first,
                // and only then mark the AI start finished so any failure before card
                // persistence fails closed.
                recovered_from_save_error = true;
                let short_detail = format!("Could not save step result: {}", err.message);
                let detail = match reply_text_fallback
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
                    .and_then(|t| safety::scan_and_clean(t, privs).ok())
                {
                    Some(cleaned) => {
                        format!(
                            "Could not save step result ({}): {}",
                            err.message, cleaned.text
                        )
                    }
                    None => short_detail.clone(),
                };
                let conn_ref = drv.conn_mut();
                let tx = conn_ref.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let saved_detail = if step_progress::record_step_try_with_reason_in_tx(
                    &tx,
                    &block.run_id,
                    &prepared.canonical_step,
                    None,
                    None,
                    Some(&detail),
                    prepared.total_starts,
                    now,
                )
                .is_ok()
                {
                    detail
                } else {
                    // AA6: if saving the long text fails, fall back to the short error reason
                    // without the long text so the card still opens and blocks a new start.
                    step_progress::record_step_try_with_reason_in_tx(
                        &tx,
                        &block.run_id,
                        &prepared.canonical_step,
                        None,
                        None,
                        Some(&short_detail),
                        prepared.total_starts,
                        now,
                    )?;
                    short_detail
                };
                tx.commit()?;
                DriverOutcome::NeedsFailedStepCard {
                    stage_id: prepared.canonical_step.clone(),
                    try_count: prepared.total_starts,
                    last_reason: Some(saved_detail),
                }
            }
            Err(err) => return Err(err),
        };
        let conn = drv.into_conn();
        let work_showable = match &outcome {
            DriverOutcome::NeedsFailedStepCard { .. } => {
                compute_live_work_from_store_and_disk(conn, &block.run_id, &[], tracked_files)?
                    .is_some()
            }
            _ => true,
        };
        let finish_start_in_card_tx =
            recovered_from_save_error.then_some(prepared.start_id.as_str());
        let cid = persist_app_card_for_outcome_with_start_finish(
            conn,
            block,
            &outcome,
            tracked_files,
            privs,
            work_showable,
            now,
            finish_start_in_card_tx,
        )?;
        if matches!(
            outcome,
            DriverOutcome::Stepped { .. } | DriverOutcome::BlockReportReady { .. }
        ) {
            let _ = conn.execute(
                "DELETE FROM blocks_v1_step_excluded_ais
                 WHERE run_id = ?1 AND canonical_step = ?2",
                params![&block.run_id, &prepared.canonical_step],
            );
        }
        let _ = conn.execute(
            "DELETE FROM blocks_v1_held_ai_results WHERE run_id = ?1 AND start_id = ?2",
            params![&block.run_id, &prepared.start_id],
        );
        Ok((outcome, cid))
    }

    /// Executes one interactive step of `block` through `BlockDriver::step_once_interactive` and
    /// persists any authoritative app card (R2) if the step stops on a person decision. Returns
    /// `(outcome, persisted_app_card_id)`.
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_v1_step_block<P: driver::DriverPort>(
        &self,
        block: &ServerBlock,
        port: &mut P,
        tracked_files: &[String],
        supported_piece: u32,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
    ) -> Result<(DriverOutcome, Option<String>)> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let drv = BlockDriver::with_piece(conn, supported_piece);
            Self::blocks_v1_step_block_with_driver(
                drv,
                block,
                port,
                tracked_files,
                &privs,
                where_checked_this_session,
                old_ai_confirmed_gone,
                &now,
            )
        })
    }

    /// Test-only variant of [`Self::blocks_v1_step_block`] accepting
    /// [`super::runner::RunnerFaults`] for rule-removal mutation verification (V7).
    #[cfg(any(test, feature = "test-fixtures"))]
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_v1_step_block_with_faults<P: driver::DriverPort>(
        &self,
        block: &ServerBlock,
        port: &mut P,
        tracked_files: &[String],
        supported_piece: u32,
        faults: super::runner::RunnerFaults,
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
    ) -> Result<(DriverOutcome, Option<String>)> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            let drv = BlockDriver::with_piece_and_faults(conn, supported_piece, faults);
            Self::blocks_v1_step_block_with_driver(
                drv,
                block,
                port,
                tracked_files,
                &privs,
                where_checked_this_session,
                old_ai_confirmed_gone,
                &now,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn blocks_v1_step_block_with_driver<P: driver::DriverPort>(
        mut drv: BlockDriver<'_>,
        block: &ServerBlock,
        port: &mut P,
        tracked_files: &[String],
        privs: &[String],
        where_checked_this_session: bool,
        old_ai_confirmed_gone: bool,
        now: &str,
    ) -> Result<(DriverOutcome, Option<String>)> {
        let mut st = match drv.init_or_resume_block(block, now)? {
            Ok(s) => s,
            Err(outcome) => {
                let conn = drv.into_conn();
                let cid = persist_app_card_for_outcome(
                    conn,
                    block,
                    &outcome,
                    tracked_files,
                    privs,
                    true,
                    now,
                )?;
                return Ok((outcome, cid));
            }
        };
        let outcome = drv.step_once_interactive(
            block,
            &mut st,
            port,
            tracked_files,
            privs,
            restart_recovery::ServerCapabilitiesState::KnownWithBlocksV1,
            where_checked_this_session,
            old_ai_confirmed_gone,
            now,
        )?;
        let conn = drv.into_conn();
        let work_showable = match &outcome {
            DriverOutcome::NeedsFailedStepCard { .. } => {
                compute_live_work_from_store_and_disk(conn, &block.run_id, &[], tracked_files)?
                    .is_some()
            }
            _ => true,
        };
        let cid = persist_app_card_for_outcome(
            conn,
            block,
            &outcome,
            tracked_files,
            privs,
            work_showable,
            now,
        )?;
        Ok((outcome, cid))
    }

    /// Saves local-only run metadata (`project_id`, `run_folder`) in `blocks_v1_run_local_meta`
    /// so the local folder path never travels inside `inputs` to the server (W8).
    pub fn blocks_v1_save_run_local_meta(
        &self,
        run_id: &str,
        project_id: Option<&str>,
        run_folder: Option<&str>,
    ) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            conn.execute(
                "INSERT INTO blocks_v1_run_local_meta (
                    run_id, project_id, run_folder, updated_at
                ) VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(run_id) DO UPDATE SET
                    project_id = COALESCE(excluded.project_id, project_id),
                    run_folder = COALESCE(excluded.run_folder, run_folder),
                    updated_at = excluded.updated_at",
                params![run_id, project_id, run_folder, now],
            )?;
            Ok(())
        })
    }

    /// Loads local-only run metadata (`(project_id, run_folder)`) for `run_id` (W8).
    pub fn blocks_v1_load_run_local_meta(
        &self,
        run_id: &str,
    ) -> Result<Option<(Option<String>, Option<String>)>> {
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            let row = conn
                .query_row(
                    "SELECT project_id, run_folder FROM blocks_v1_run_local_meta
                     WHERE run_id = ?1",
                    params![run_id],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    /// Records the outcome of a contract trial for `(program, program_version)` (W9).
    pub fn blocks_v1_record_program_trial(
        &self,
        program: &str,
        program_version: &str,
        tried_ok: bool,
    ) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            pre_start::record_program_trial(conn, program, program_version, tried_ok, &now)
        })
    }

    /// Records the outcome of a real short contract trial (`tried_ok = 2` on pass, `0` on fail;
    /// Y5, CONTRACT 114-115).
    pub fn blocks_v1_record_real_program_trial(
        &self,
        program: &str,
        program_version: &str,
        passed: bool,
    ) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            pre_start::record_real_program_trial(conn, program, program_version, passed, &now)
        })
    }

    /// Consumes a queued `"try_again"` action on a `before_ai_start` card that requested a
    /// real short contract trial for an unproven `(account_id, program, program_version)` (Y5).
    pub fn blocks_v1_take_pending_program_trial_request(
        &self,
        run_id: &str,
    ) -> Result<Option<(String, String, String)>> {
        let pending = self.blocks_v1_pending_card_actions(run_id)?;
        for act in pending {
            if act.card_kind != "before_ai_start" || act.action != "try_again" {
                continue;
            }
            let card_display: Option<Value> = self.read(|conn| {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT card_display_json FROM blocks_v1_open_cards WHERE card_id = ?1",
                        params![&act.card_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()))
            })?;
            let Some(disp) = card_display else {
                continue;
            };
            if disp.get("needs_program_trial").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(account_id) = disp
                .get("account_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
            else {
                continue;
            };
            let Some(program) = disp
                .get("program")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
            else {
                continue;
            };
            let Some(program_version) = disp
                .get("program_version")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
            else {
                continue;
            };
            self.blocks_v1_consume_card_action(&act.action_id)?;
            return Ok(Some((account_id, program, program_version)));
        }
        Ok(None)
    }

    /// Returns whether `(program, program_version)` has any recorded contract trial (passing or
    /// failed) so automatic trial registration never overwrites a failed trial (W9).
    pub fn blocks_v1_has_any_program_trial(
        &self,
        program: &str,
        program_version: &str,
    ) -> Result<bool> {
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            pre_start::has_any_program_trial(conn, program, program_version)
        })
    }

    /// Returns `Some(card_id)` when `run_id` currently has an unanswered open card (X1/X2).
    pub fn blocks_v1_unanswered_open_card_id(&self, run_id: &str) -> Result<Option<String>> {
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            let cid = conn
                .query_row(
                    "SELECT card_id FROM blocks_v1_open_cards
                     WHERE run_id = ?1 AND answered = 0
                     ORDER BY rowid DESC LIMIT 1",
                    params![run_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            Ok(cid)
        })
    }

    /// Saves the Brain account ID that owns `run_id` in local-only `blocks_v1_run_local_meta` (X4).
    pub fn blocks_v1_save_run_account(&self, run_id: &str, account_id: &str) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            // Z5: write-once owner — once an account owns `run_id`, a second account may never
            // overwrite it.
            conn.execute(
                "INSERT INTO blocks_v1_run_local_meta (run_id, account_id, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(run_id) DO UPDATE SET
                     account_id = COALESCE(blocks_v1_run_local_meta.account_id, excluded.account_id),
                     updated_at = excluded.updated_at",
                params![run_id, account_id, now],
            )?;
            Ok(())
        })
    }

    /// Loads the Brain account ID that owns `run_id`, if recorded (X4).
    pub fn blocks_v1_load_run_account(&self, run_id: &str) -> Result<Option<String>> {
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            let acc = conn
                .query_row(
                    "SELECT account_id FROM blocks_v1_run_local_meta WHERE run_id = ?1",
                    params![run_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            Ok(acc)
        })
    }

    /// Returns whether `(program, program_version)` has a passing contract trial on record (W9).
    pub fn blocks_v1_has_passed_program_trial(
        &self,
        program: &str,
        program_version: &str,
    ) -> Result<bool> {
        self.with_conn_mut(|conn| {
            ensure_tables(conn)?;
            pre_start::has_passed_program_trial(conn, program, program_version)
        })
    }

    /// Persists or clears the visible waiting reason for `run_id` (BB2). Cleaned before saving so
    /// no private value can ever appear in `blocks_v1.list` or the window.
    pub fn blocks_v1_set_waiting_reason(&self, run_id: &str, reason: Option<&str>) -> Result<()> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        let cleaned = reason.map(str::trim).filter(|s| !s.is_empty()).map(|r| {
            safety::scan_and_clean(r, &privs)
                .map(|c| c.text)
                .unwrap_or_else(|_| "Waiting to continue".to_owned())
        });
        self.with_conn_mut(|conn| {
            match cleaned {
                Some(r) => {
                    conn.execute(
                        "INSERT INTO blocks_v1_waiting_reasons (run_id, reason, updated_at)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(run_id) DO UPDATE SET
                             reason = excluded.reason,
                             updated_at = excluded.updated_at",
                        params![run_id, r, now],
                    )?;
                }
                None => {
                    conn.execute(
                        "DELETE FROM blocks_v1_waiting_reasons WHERE run_id = ?1",
                        params![run_id],
                    )?;
                }
            }
            Ok(())
        })
    }

    /// Persists a held AI result (behind a `late_no` hold card) in SQLite inside ONE `IMMEDIATE`
    /// transaction after verifying the run is still in `late_no_hold` and not stopped (so a
    /// concurrent Stop can never be overwritten), scrubbing ALL serialized fields with the same
    /// private-value cleaner used for every saved result (BB4). Returns `Ok(true)` if persisted
    /// or `Ok(false)` if the hold was already cleared or stopped.
    pub fn blocks_v1_save_held_ai_result_if_held(
        &self,
        run_id: &str,
        held: &PersistedHeldAiResult,
    ) -> Result<bool> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| {
            global_run_locks().with_lock(run_id, || {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mv = one_move::load_state(&tx, run_id)?;
                if !mv.late_no_hold || mv.stopped_by_person || mv.late_no_stop_pressed {
                    return Ok(false);
                }
                let clean_json_val = |val: Value| -> Result<String> {
                    let cleaned = safety::clean_json_value_everywhere(&val, &privs)?;
                    serde_json::to_string(&cleaned).map_err(|e| {
                        WorkflowError::invalid(format!("serialize cleaned held json: {e}"))
                    })
                };
                let prepared_json =
                    clean_json_val(serde_json::to_value(&held.prepared).map_err(|e| {
                        WorkflowError::invalid(format!("serialize held prepared step: {e}"))
                    })?)?;
                let reply_json =
                    clean_json_val(serde_json::to_value(&held.reply).map_err(|e| {
                        WorkflowError::invalid(format!("serialize held reply: {e}"))
                    })?)?;
                let chosen_opt_cleaned = held
                    .chosen_opt
                    .as_deref()
                    .map(|s| {
                        safety::scan_and_clean(s, &privs)
                            .map(|c| c.text)
                            .map_err(|e| WorkflowError::invalid(e.reason))
                    })
                    .transpose()?;
                let author_json = held
                    .author_record
                    .as_ref()
                    .map(|a| {
                        clean_json_val(serde_json::to_value(a).map_err(|e| {
                            WorkflowError::invalid(format!("serialize held author: {e}"))
                        })?)
                    })
                    .transpose()?;
                let existing_json =
                    clean_json_val(serde_json::to_value(&held.existing_before).map_err(|e| {
                        WorkflowError::invalid(format!("serialize held files: {e}"))
                    })?)?;
                tx.execute(
                    "INSERT INTO blocks_v1_held_ai_results (
                        run_id, start_id, canonical_step, prepared_json, reply_json,
                        chosen_opt, author_record_json, existing_before_json, saved_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                    ON CONFLICT(run_id) DO UPDATE SET
                        start_id = excluded.start_id,
                        canonical_step = excluded.canonical_step,
                        prepared_json = excluded.prepared_json,
                        reply_json = excluded.reply_json,
                        chosen_opt = excluded.chosen_opt,
                        author_record_json = excluded.author_record_json,
                        existing_before_json = excluded.existing_before_json,
                        saved_at = excluded.saved_at",
                    params![
                        run_id,
                        &held.prepared.start_id,
                        &held.prepared.canonical_step,
                        prepared_json,
                        reply_json,
                        &chosen_opt_cleaned,
                        author_json,
                        existing_json,
                        now,
                    ],
                )?;
                tx.commit()?;
                Ok(true)
            })
        })
    }

    /// Loads any persisted held AI result for `run_id` WITHOUT deleting it (deletion happens
    /// only after `blocks_v1_finish_ai_step_with_faults` commits, or on Stop / "Stop it" / run
    /// end) so a crash or commit error never loses completed work (BB4).
    pub fn blocks_v1_load_held_ai_result(
        &self,
        run_id: &str,
    ) -> Result<Option<PersistedHeldAiResult>> {
        self.read(|conn| {
            #[allow(clippy::type_complexity)]
            let row: Option<(String, String, Option<String>, Option<String>, String)> = conn
                .query_row(
                    "SELECT prepared_json, reply_json, chosen_opt, author_record_json, existing_before_json
                     FROM blocks_v1_held_ai_results
                     WHERE run_id = ?1",
                    params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((prep_s, rep_s, chosen_opt, auth_s, exist_s)) = row else {
                return Ok(None);
            };
            let prepared: driver::PreparedAiStep = serde_json::from_str(&prep_s)
                .map_err(|e| WorkflowError::invalid(format!("corrupt held prepared_json: {e}")))?;
            let reply: super::runner::AiStepReply = serde_json::from_str(&rep_s)
                .map_err(|e| WorkflowError::invalid(format!("corrupt held reply_json: {e}")))?;
            let author_record: Option<who_checks::AuthorRecord> = auth_s
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|e| WorkflowError::invalid(format!("corrupt held author_json: {e}")))?;
            let existing_before: Vec<String> = serde_json::from_str(&exist_s)
                .map_err(|e| WorkflowError::invalid(format!("corrupt held files_json: {e}")))?;
            Ok(Some(PersistedHeldAiResult {
                prepared,
                reply,
                chosen_opt,
                author_record,
                existing_before,
            }))
        })
    }

    /// Drops any persisted held AI result for `run_id` (BB4).
    pub fn blocks_v1_clear_held_ai_result(&self, run_id: &str) -> Result<()> {
        self.with_conn_mut(|conn| {
            conn.execute(
                "DELETE FROM blocks_v1_held_ai_results WHERE run_id = ?1",
                params![run_id],
            )?;
            Ok(())
        })
    }
}

/// Durable representation of an AI step result held while a `late_no` card is open (BB4).
#[derive(Debug, Clone)]
pub struct PersistedHeldAiResult {
    pub prepared: driver::PreparedAiStep,
    pub reply: super::runner::AiStepReply,
    pub chosen_opt: Option<String>,
    pub author_record: Option<who_checks::AuthorRecord>,
    pub existing_before: Vec<String>,
}

/// Lists `(account_id, model)` pairs explicitly excluded by `"Choose another AI"` for
/// `(run_id, canonical_step)` using an independent read-only connection (BB13).
pub fn list_excluded_step_ais_readonly(
    db_path: &Path,
    run_id: &str,
    canonical_step: &str,
) -> Result<Vec<(String, String)>> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let Ok(mut stmt) = conn.prepare(
        "SELECT account_id, model FROM blocks_v1_step_excluded_ais
         WHERE run_id = ?1 AND canonical_step = ?2
         ORDER BY excluded_at ASC",
    ) else {
        return Ok(Vec::new());
    };
    let rows = stmt
        .query_map(params![run_id, canonical_step], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Counts how many times the person clicked `"Choose another AI"` for `run_id` using an
/// independent read-only connection so pre-start selection can advance to the next ranked account
/// without deadlocking the workflow write mutex (Y6).
pub fn count_choose_another_ai_readonly(db_path: &Path, run_id: &str) -> Result<usize> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM blocks_v1_card_actions
             WHERE run_id = ?1 AND action = 'choose_another_ai'",
            params![run_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Ok(count.max(0) as usize)
}

/// Read-only snapshot of `"who_checks"` grants, `subject_version_key`, and recorded author models
/// for `(run_id, check_step_id, reviewed_steps)` on a single independent read-only connection (AA3/CC1/CC4/CC11).
#[derive(Debug, Clone, Default)]
pub struct WhoChecksReadonlySnapshot {
    pub grant_action: Option<String>,
    pub author_models: Vec<String>,
    pub subject_version_key: String,
    /// True when any reviewed step has a missing, empty, or unknown recorded author model (CC4:
    /// unknown author means nobody fits automatically; open `"who_checks"`).
    pub has_unknown_author: bool,
}

/// Checks whether the person has explicitly granted a one-check choice (`use_same_model_fresh` /
/// `i_check_myself`) for `(run_id, check_step_id, subject_version_key)` or enabled the project
/// setting (`blocks_v1_project_who_checks`) for `project_id`, and collects the recorded author
/// models for `reviewed_steps` using ONE independent read-only connection (AA3/CC1/CC4/CC11).
pub fn load_who_checks_grant_readonly(
    db_path: &Path,
    run_id: &str,
    check_step_id: &str,
    project_id: Option<&str>,
    reviewed_steps: &[String],
) -> Result<WhoChecksReadonlySnapshot> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut snap = WhoChecksReadonlySnapshot {
        subject_version_key: who_checks::compute_subject_version_key(
            &conn,
            run_id,
            reviewed_steps,
        )?,
        ..WhoChecksReadonlySnapshot::default()
    };
    let mut stmt = conn.prepare(
        "SELECT DISTINCT model FROM blocks_v1_work_authors
         WHERE run_id = ?1 AND (item_key = ?2 OR item_key = ?3)",
    )?;
    for step_id in reviewed_steps {
        let bare = step_id.rsplit('/').next().unwrap_or(step_id.as_str());
        let rows = stmt
            .query_map(params![run_id, step_id, bare], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            snap.has_unknown_author = true;
        }
        for m in rows {
            let trimmed = m.trim();
            if trimmed.is_empty() || trimmed == "__unknown_author__" {
                snap.has_unknown_author = true;
            } else if !snap.author_models.iter().any(|x| x == trimmed) {
                snap.author_models.push(trimmed.to_owned());
            }
        }
    }
    if let Some(once_action) =
        who_checks::lookup_who_checks_once(&conn, run_id, check_step_id, &snap.subject_version_key)?
    {
        snap.grant_action = Some(once_action);
        return Ok(snap);
    }
    if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
        if who_checks::get_project_allow_same_model_fresh(&conn, pid)? {
            snap.grant_action = Some("always_in_project".to_owned());
        }
    }
    Ok(snap)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectWhoChecksGetParams {
    project_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectWhoChecksSetParams {
    project_id: String,
    allow_same_model_fresh: bool,
}

impl Workflows {
    /// `blocks_v1.project_who_checks_get`: reads the explicit project-level setting for letting
    /// the same model check in a fresh start (CC11).
    pub fn blocks_v1_project_who_checks_get(&self, raw: Value) -> Result<Value> {
        let p: ProjectWhoChecksGetParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!(
                "invalid blocks_v1.project_who_checks_get params: {e}"
            ))
        })?;
        let pid = p.project_id.trim();
        if pid.is_empty() {
            return Err(WorkflowError::invalid("missing `project_id`"));
        }
        self.read(|conn| {
            let allow = who_checks::get_project_allow_same_model_fresh(conn, pid)?;
            Ok(json!({
                "project_id": pid,
                "allow_same_model_fresh": allow,
            }))
        })
    }

    /// `blocks_v1.project_who_checks_set`: updates or revokes the explicit project-level setting
    /// for letting the same model check in a fresh start (CC11).
    pub fn blocks_v1_project_who_checks_set(&self, raw: Value) -> Result<Value> {
        let p: ProjectWhoChecksSetParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!(
                "invalid blocks_v1.project_who_checks_set params: {e}"
            ))
        })?;
        let pid = p.project_id.trim();
        if pid.is_empty() {
            return Err(WorkflowError::invalid("missing `project_id`"));
        }
        let now = now_iso();
        self.with_conn_mut(|conn| {
            who_checks::set_project_allow_same_model_fresh(
                conn,
                pid,
                p.allow_same_model_fresh,
                &now,
            )?;
            Ok(json!({
                "project_id": pid,
                "allow_same_model_fresh": p.allow_same_model_fresh,
            }))
        })
    }

    /// Returns this computer's dedicated random UUID for `blocks.v1` (CONTRACT line 671).
    /// Generated once and stored in `blocks_v1_meta` alongside the run records — never derived
    /// from machine/account identity and never shared with telemetry `store_id`.
    pub fn blocks_v1_computer_id(&self) -> Result<String> {
        self.with_conn_mut(|conn| {
            if let Some(existing) = conn
                .query_row(
                    "SELECT value FROM blocks_v1_meta WHERE key = 'computer_id'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                if uuid::Uuid::parse_str(existing.trim()).is_ok() {
                    return Ok(existing.trim().to_owned());
                }
            }
            let fresh = uuid::Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO blocks_v1_meta (key, value) VALUES ('computer_id', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![&fresh],
            )?;
            Ok(fresh)
        })
    }

    /// Marks the end report for `run_id` as seen by the person so it no longer surfaces in
    /// `blocks_v1.list` across restarts.
    pub fn blocks_v1_report_seen(&self, raw: Value) -> Result<Value> {
        let p: ReportParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.report_seen params: {e}"))
        })?;
        let now = now_iso();
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO blocks_v1_end_reports (run_id, outcome, detail, seen_at, updated_at)
                 VALUES (?1, 'done', NULL, ?2, ?2)
                 ON CONFLICT(run_id) DO UPDATE SET seen_at = ?2, updated_at = ?2",
                params![&p.run_id, &now],
            )?;
            Ok(json!({
                "run_id": p.run_id,
                "seen": true,
            }))
        })
    }

    /// Marks `run_id` ended with an explicit end-report `outcome` (`done`, `stopped`, `refused`,
    /// `broken_off`) and records an unseen end report row atomically.
    pub fn blocks_v1_mark_run_ended_with_outcome(
        &self,
        run_id: &str,
        outcome: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        let now = now_iso();
        self.with_conn_mut(|conn| {
            global_run_locks().with_lock(run_id, || {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut move_st = one_move::load_state(&tx, run_id)?;
                move_st.begun = BegunState::RunAlreadyFinished;
                move_st.pending_report = None;
                move_st.report_in_flight = false;
                move_st.late_no_hold = false;
                move_st.late_no_stop_pressed = false;
                one_move::save_state(&tx, &move_st, &now)?;
                restart_recovery::upsert_local_run_in_tx(&tx, run_id, LocalRunState::Ended, &now)?;
                upsert_unseen_end_report_in_tx(&tx, run_id, outcome, detail, &now)?;
                tx.commit()?;
                Ok(())
            })
        })
    }

    /// Test helper: records a pre-run file baseline for `file_path` under `run_id`.
    pub fn blocks_v1_record_file_baseline_for_test(
        &self,
        run_id: &str,
        file_path: &Path,
        baseline_text: Option<&str>,
    ) -> Result<()> {
        let now = now_iso();
        let path_str = file_path.to_string_lossy().into_owned();
        let existed = i64::from(baseline_text.is_some());
        let sha = baseline_text.map(|t| safety::sha256_hex(t.as_bytes()));
        self.with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO blocks_v1_file_baselines
                 (run_id, file_path, existed, baseline_text, raw_sha256, unshowable, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)
                 ON CONFLICT(run_id, file_path) DO UPDATE SET
                   existed = excluded.existed,
                   baseline_text = excluded.baseline_text,
                   raw_sha256 = excluded.raw_sha256,
                   recorded_at = excluded.recorded_at",
                params![run_id, path_str, existed, baseline_text, sha, now],
            )?;
            Ok(())
        })
    }

    /// Test helper: persists an open card through `persist_open_card_on_conn`.
    pub fn blocks_v1_persist_open_card_for_test(&self, spec: OpenCardSpec) -> Result<String> {
        let now = now_iso();
        let privs = self.daemon_private_values();
        self.with_conn_mut(|conn| persist_open_card_on_conn(conn, spec, &privs, &now))
    }

    /// Test helper: evaluates `pre_start::check_and_record_ai_start` against the workflow DB.
    pub fn blocks_v1_check_pre_start_for_test(
        &self,
        input: &pre_start::PreStartInput,
    ) -> Result<PreStartDecision> {
        let now = now_iso();
        let start_id = format!("start-test-{}", uuid::Uuid::new_v4());
        self.with_conn_mut(|conn| {
            pre_start::check_and_record_ai_start(conn, input, &start_id, &now)
        })
    }
}

fn upsert_unseen_end_report_in_tx(
    tx: &Connection,
    run_id: &str,
    outcome: &str,
    detail: Option<&str>,
    now: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO blocks_v1_end_reports (run_id, outcome, detail, seen_at, updated_at)
         VALUES (?1, ?2, ?3, NULL, ?4)
         ON CONFLICT(run_id) DO UPDATE SET
           outcome = excluded.outcome,
           detail = COALESCE(excluded.detail, blocks_v1_end_reports.detail),
           updated_at = excluded.updated_at",
        params![run_id, outcome, detail, now],
    )?;
    Ok(())
}

fn build_unseen_end_report_json(conn: &Connection, run_id: &str) -> Result<Option<Value>> {
    let row: Option<(String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT outcome, detail, seen_at FROM blocks_v1_end_reports WHERE run_id = ?1",
            params![run_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (outcome, detail) = match row {
        Some((_, _, Some(_seen_at))) => return Ok(None),
        Some((outcome, detail, None)) => (outcome, detail),
        None => ("ended".to_owned(), None),
    };
    let partial_steps: Vec<String> = safety::list_partial_steps(conn, run_id)?
        .into_iter()
        .map(|s| s.step_id)
        .collect();
    let open_pts: Vec<String> = open_points::list_points(conn, run_id)?
        .into_iter()
        .filter(|pt| pt.is_open())
        .map(|pt| pt.reason)
        .collect();
    let outside_changes: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT paths_summary FROM blocks_v1_outside_changes
             WHERE run_id = ?1
             ORDER BY recorded_at ASC",
        )?;
        let rows = stmt
            .query_map(params![run_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let (checks, checked_by) = who_checks::summarize_run_checks(conn, run_id)?;
    let draft_message = one_move::load_state(conn, run_id)?.draft_message;
    Ok(Some(json!({
        "run_id": run_id,
        "outcome": outcome,
        "detail": detail,
        "partial_steps": partial_steps,
        "missing_steps": open_pts,
        "outside_changes": outside_changes,
        "checked_by": checked_by,
        "checks": checks,
        "draft_message": draft_message,
        "seen": false,
    })))
}
