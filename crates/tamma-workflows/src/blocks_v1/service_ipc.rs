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
use super::driver::{self, BlockDriver, DriverFrame, PersistedDriverState, ServerBlock};
use super::one_move::{self, global_run_locks, BegunState, OutboundAction};
use super::open_points;
use super::open_wish;
use super::refusals;
use super::restart_recovery::{self, LocalRunState};
use super::safety;
use super::step_progress;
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
        ("waiting_for_provider", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
        ("waiting_for_provider", "wait") => Some(AppCardAction::WaitForAi),
        ("waiting_for_provider", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("before_ai_start", "yes") => Some(AppCardAction::AllowOneStart),
        ("before_ai_start", "no") => Some(AppCardAction::RefuseStart),
        ("before_ai_start", "try_again") => Some(AppCardAction::TryAgain),
        ("before_ai_start", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
        ("before_ai_start", "end_the_run") => Some(AppCardAction::EndTheRun),
        ("who_checks", "choose_another_ai") => Some(AppCardAction::ChooseAnotherAi),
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

/// Computes a live `(version_sum, digest)` directly from SQLite step texts AND real on-disk
/// Single-snapshot helper (R7): reads `blocks_v1_texts` and each tracked file ONCE, deriving
/// BOTH the live `(version_sum, digest)` AND the cleaned `changed_files` display array from the
/// exact same bytes so the card can never show different bytes than the digest authorizes.
/// - Deleted tracked files (`ErrorKind::NotFound`) get their own `"deleted"` digest + display state.
/// - Non-UTF-8 tracked files get their own `"binary"` digest + display state.
/// - Any other I/O error fails closed (`Ok(None)`), stripping `yes` and never emitting an empty
///   list for an unreadable file.
pub(crate) fn compute_live_work_and_changed_files_snapshot(
    conn: &Connection,
    run_id: &str,
    reads: &[String],
    tracked_files: &[String],
    private_values: &[String],
) -> Result<Option<(u32, String, Vec<Value>)>> {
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

    let mut changed_files = Vec::with_capacity(tracked_files.len());
    for file_path in tracked_files {
        let cleaned_path = safety::scan_and_clean(file_path, private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text;
        match std::fs::read(Path::new(file_path)) {
            Ok(bytes) => {
                ver_sum = ver_sum.saturating_add(1);
                let sha = safety::sha256_hex(&bytes);
                match std::str::from_utf8(&bytes) {
                    Ok(text) => {
                        let cleaned_text = safety::scan_and_clean(text, private_values)
                            .map_err(|e| WorkflowError::invalid(e.reason))?
                            .text;
                        digest_input.push_str("file:");
                        digest_input.push_str(file_path);
                        digest_input.push_str(":text:");
                        digest_input.push_str(&sha);
                        digest_input.push('\n');
                        changed_files.push(json!({
                            "path": cleaned_path,
                            "state": "modified",
                            "content": cleaned_text,
                            "sha256": sha,
                            "diff_link": format!("diff://{cleaned_path}"),
                        }));
                    }
                    Err(_) => {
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
                            "summary": format!("Binary file ({} bytes)", bytes.len()),
                            "diff_link": format!("diff://{cleaned_path}"),
                        }));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ver_sum = ver_sum.saturating_add(1);
                digest_input.push_str("file:");
                digest_input.push_str(file_path);
                digest_input.push_str(":deleted\n");
                changed_files.push(json!({
                    "path": cleaned_path,
                    "state": "deleted",
                    "summary": "Deleted",
                    "diff_link": format!("diff://{cleaned_path}"),
                }));
            }
            Err(_) => return Ok(None),
        }
    }
    let dig = if digest_input.is_empty() {
        String::new()
    } else {
        safety::sha256_hex(digest_input.as_bytes())
    };
    Ok(Some((ver_sum, dig, changed_files)))
}

/// Computes live `(version_sum, digest)` directly from `blocks_v1_texts` and on-disk
/// `tracked_files` (delegating to [`compute_live_work_and_changed_files_snapshot`]).
pub(crate) fn compute_live_work_from_store_and_disk(
    conn: &Connection,
    run_id: &str,
    reads: &[String],
    tracked_files: &[String],
) -> Result<Option<(u32, String)>> {
    Ok(
        compute_live_work_and_changed_files_snapshot(conn, run_id, reads, tracked_files, &[])?
            .map(|(v, d, _)| (v, d)),
    )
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
pub fn persist_open_card_on_conn(
    conn: &mut Connection,
    spec: OpenCardSpec,
    now: &str,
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
    let live_snap = compute_live_work_and_changed_files_snapshot(
        conn,
        &spec.run_id,
        &spec.reads,
        &spec.tracked_files,
        &[],
    )?;
    let (shown_version, shown_digest, effective_showable, snap_changed_files) = match live_snap {
        Some((v, d, cf)) => (v, d, spec.work_showable, cf),
        None => (0, String::new(), false, Vec::new()),
    };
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
            if !spec.tracked_files.is_empty() {
                // R7: overwrite `changed_files` from the EXACT same single disk read that
                // produced `shown_digest` so the window can never display different bytes than
                // the digest authorizes.
                obj.insert(
                    "changed_files".into(),
                    Value::Array(if effective_showable {
                        snap_changed_files
                    } else {
                        Vec::new()
                    }),
                );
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
        tx.commit()?;
        Ok(spec.card_id)
    })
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
    let (shown_ver, shown_dig, effective_showable, changed_files_json) = if live_snap.is_some() {
        match compute_live_work_and_changed_files_snapshot(
            tx,
            &old.run_id,
            &old.reads,
            &old.tracked_files,
            private_values,
        )? {
            Some((v, d, cf)) => (v, d, old.work_showable, cf),
            None => (0, String::new(), false, Vec::new()),
        }
    } else {
        (0, String::new(), false, Vec::new())
    };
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

impl Workflows {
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
        self.with_conn_mut(|conn| persist_open_card_on_conn(conn, spec, &now))
    }

    /// `blocks_v1.open_card`: returns the single active (`answered = 0`) daemon-owned open card
    /// for `run_id` (including `late_no` cards) with its exact saved display payload, version,
    /// digest, open points, and buttons so window reloads restore it identically.
    pub fn blocks_v1_get_open_card(&self, raw: Value) -> Result<Value> {
        let p: OpenCardReadParams = serde_json::from_value(raw).map_err(|e| {
            WorkflowError::invalid(format!("invalid blocks_v1.open_card params: {e}"))
        })?;
        self.read(|conn| {
            let cid: Option<String> = conn
                .query_row(
                    "SELECT card_id FROM blocks_v1_open_cards
                     WHERE run_id = ?1 AND answered = 0
                     ORDER BY created_at DESC, rowid DESC
                     LIMIT 1",
                    params![p.run_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(card_id) = cid else {
                return Ok(json!({ "run_id": p.run_id, "card": Value::Null }));
            };
            let Some(card) = load_open_card(conn, &card_id)? else {
                return Ok(json!({ "run_id": p.run_id, "card": Value::Null }));
            };
            let display: Value =
                serde_json::from_str(&card.card_display_json).unwrap_or_else(|_| json!({}));
            let all_live_points = open_points::list_points(conn, &p.run_id)?;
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
            Ok(json!({
                "run_id": p.run_id,
                "card": {
                    "card_id": card.card_id,
                    "card_kind": card.card_kind,
                    "question_id": card.question_id,
                    "step_id": card.step_id,
                    "shown_version": card.shown_version,
                    "shown_digest": card.shown_digest,
                    "shown_open_points": pts,
                    "work_showable": card.work_showable,
                    "offers_tick": card.offers_tick,
                    "buttons": card.buttons,
                    "late_no_needs_words": card.late_no_needs_words,
                    "display": display,
                }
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
                // Item 9: `ReportKept426` and `CannotAskNow` runs are still open — `EndTheRun`
                // ALWAYS works (and `LookAgain`/`TryAgain` work on them too). Only `Ended`,
                // missing run, or an already-recorded stop is terminal.
                let is_terminal = matches!(local_state, None | Some(LocalRunState::Ended))
                    || move_state.stopped_by_person
                    || move_state.late_no_stop_pressed;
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
                            one_move::save_state(&tx, &st, &now)?;
                            ("action_applied", 1)
                        }
                        AppCardAction::LateNoStopIt => {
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
                            drv_st.last_chosen_option = Some(action.as_str().to_owned());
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
                                    BlockDriver::compute_transition_for_route(
                                        &blk,
                                        &drv_st,
                                        without_it_route,
                                        "go_on_without_it",
                                    )?;
                                tx.execute(
                                    "UPDATE blocks_v1_open_points
                                     SET settled_for_version = subject_version, settled_at = ?3
                                     WHERE run_id = ?1 AND subject_key = ?2
                                       AND kind IN ('failed', 'not_done')",
                                    params![saved_card.run_id, saved_card.step_id, now],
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
                            driver::save_driver_state_in_tx(&tx, &next_st, &now)?;
                            ("action_applied", 1)
                        }
                        AppCardAction::GoOn => {
                            // Item 7 (CONTRACT line 194): settle ONLY this circle standstill;
                            // NEVER clear flow counters (`drv_st.loops`)!
                            if let Some(mut drv_st) =
                                driver::load_driver_state(&tx, &saved_card.run_id)?
                            {
                                drv_st.last_chosen_option = Some(action.as_str().to_owned());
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
                        AppCardAction::LookAgain
                        | AppCardAction::ChooseAnotherAi
                        | AppCardAction::UseSameModelFresh
                        | AppCardAction::LetSameAiCheck
                        | AppCardAction::ICheckMyself
                        | AppCardAction::AlwaysInProject
                        | AppCardAction::WaitForAi => ("action_queued", 0),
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
                            if let Some(top) = drv_st.frames.last_mut() {
                                top.stage_id = btn.next_step.clone();
                            }
                            driver::save_driver_state_in_tx(&tx, &drv_st, &now)?;
                        }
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
}
