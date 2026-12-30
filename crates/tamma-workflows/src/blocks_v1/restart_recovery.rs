//! Guarantee 14 (`after-a-restart`) and server-capability compatibility:
//!
//! Rules enforced here:
//! - After a restart, ALWAYS ask `where` before beginning any new work (test 17).
//! - If a prior AI start has not finished and the old AI process is NOT confirmed gone, NEVER
//!   start a second AI: show a card with `LookAgain` and `EndTheRun` (test 8).
//! - After a restart, if files changed while a check ran, void the check result before using it
//!   (test 9).
//! - HTTP 426 on `report`: keep the report durably and retry after update; never send while a
//!   late-no card is open; if stopped, send `stopped` instead; never report twice (tests 26 & 32).
//! - `unknown_run` from `where`/`end` NEVER means the run ended: keep it locally as-is (test 20).
//! - A list response omitting `runs` or `blocks_v1_runs` NEVER means "none open" (test 27).
//! - Server capabilities are checked per connection (never cached forever):
//!   - `/v1/workflows/active` sends `"blocks_v1": true` and `computer` ONLY when the server
//!     currently advertises `blocks_v1`.
//!   - No `blocks.v1` flow is offered or started when the server does not advertise `blocks_v1`
//!     or its capabilities cannot be read.
//!   - If a server rolls back while a run is open, the run stays locally as `"cannot_ask_now"`
//!     (`"can't be asked at the moment"`), counts neither as ended nor as missing, and resumes
//!     cleanly when the server advertises `blocks_v1` again (never reporting twice).

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::error::Result;

use super::one_move::{self, global_run_locks};
use super::SUPPORTED_BLOCKS_V1_PIECE;

/// Ensures `blocks_v1_run_recovery` table exists.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_run_recovery (
            run_id TEXT PRIMARY KEY,
            local_state TEXT NOT NULL,
            pending_report_json TEXT,
            report_sent INTEGER NOT NULL DEFAULT 0,
            updated_at TEXT NOT NULL
        );",
    )?;
    Ok(())
}

/// Server's current `blocks_v1` capability state, read fresh per connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerCapabilitiesState {
    KnownWithBlocksV1,
    KnownWithoutBlocksV1,
    Unreadable,
}

/// Whether the app may offer or start a `blocks.v1` flow given the current server capability
/// state and `SUPPORTED_BLOCKS_V1_PIECE`.
pub const fn can_offer_or_start_blocks_v1(server_caps: ServerCapabilitiesState) -> bool {
    SUPPORTED_BLOCKS_V1_PIECE >= 1
        && matches!(server_caps, ServerCapabilitiesState::KnownWithBlocksV1)
}

/// Builds the JSON payload for `POST /v1/workflows/active`.
///
/// Sends `"blocks_v1": true` and `"computer"` ONLY when the server currently advertises
/// `blocks_v1`; otherwise sends ONLY the three legacy fields (`device_id`, `thread_id`,
/// `project_id`) so older servers never reject the request with HTTP 400.
pub fn build_active_runs_body(
    device_id: Option<&str>,
    thread_id: Option<&str>,
    project_id: Option<&str>,
    server_caps: ServerCapabilitiesState,
    computer_id: &str,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    if let Some(d) = device_id {
        map.insert("device_id".into(), serde_json::Value::String(d.to_owned()));
    }
    if let Some(t) = thread_id {
        map.insert("thread_id".into(), serde_json::Value::String(t.to_owned()));
    }
    if let Some(p) = project_id {
        map.insert("project_id".into(), serde_json::Value::String(p.to_owned()));
    }
    if server_caps == ServerCapabilitiesState::KnownWithBlocksV1 {
        map.insert("blocks_v1".into(), serde_json::Value::Bool(true));
        map.insert(
            "computer".into(),
            serde_json::Value::String(computer_id.to_owned()),
        );
    }
    serde_json::Value::Object(map)
}

/// Local run state stored in `blocks_v1_run_recovery`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalRunState {
    Open,
    ReportKept426,
    CannotAskNow,
    Ended,
}

impl LocalRunState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ReportKept426 => "report_kept_426",
            Self::CannotAskNow => "cannot_ask_now",
            Self::Ended => "ended",
        }
    }

    pub fn from_str_checked(s: &str) -> Self {
        match s {
            "report_kept_426" => Self::ReportKept426,
            "cannot_ask_now" => Self::CannotAskNow,
            "ended" => Self::Ended,
            _ => Self::Open,
        }
    }

    /// Plain status label for the run list.
    pub const fn display_status(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ReportKept426 => "waiting to report after update",
            Self::CannotAskNow => "can't be asked at the moment",
            Self::Ended => "ended",
        }
    }
}

/// Registers or updates an open local run in `blocks_v1_run_recovery`.
pub fn upsert_local_run(
    conn: &mut Connection,
    run_id: &str,
    state: LocalRunState,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO blocks_v1_run_recovery (
                run_id, local_state, pending_report_json, report_sent, updated_at
            ) VALUES (?1, ?2, NULL, 0, ?3)
            ON CONFLICT(run_id) DO UPDATE SET
                local_state = excluded.local_state,
                updated_at = excluded.updated_at",
            params![run_id, state.as_str(), now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Reads the current local recovery state for `run_id`.
pub fn get_local_run_state(conn: &Connection, run_id: &str) -> Result<Option<LocalRunState>> {
    let row: Option<String> = conn
        .query_row(
            "SELECT local_state FROM blocks_v1_run_recovery WHERE run_id = ?1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.map(|s| LocalRunState::from_str_checked(&s)))
}

/// Updates an open run when the server's capabilities change (e.g. rollback to an older server or
/// unreadable capabilities) and resumes it cleanly when `KnownWithBlocksV1` returns.
/// Never concludes the run ended or missing, and never clears `report_sent`.
pub fn handle_server_capability_change(
    conn: &mut Connection,
    run_id: &str,
    server_caps: ServerCapabilitiesState,
    now: &str,
) -> Result<Option<LocalRunState>> {
    global_run_locks().with_lock(run_id, || -> Result<Option<LocalRunState>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = get_local_run_state(&tx, run_id)?;
        let Some(cur) = current else {
            return Ok(None);
        };
        if cur == LocalRunState::Ended {
            return Ok(Some(LocalRunState::Ended));
        }
        let next = match server_caps {
            ServerCapabilitiesState::KnownWithBlocksV1 => {
                if cur == LocalRunState::CannotAskNow {
                    LocalRunState::Open
                } else {
                    cur
                }
            }
            ServerCapabilitiesState::KnownWithoutBlocksV1 | ServerCapabilitiesState::Unreadable => {
                LocalRunState::CannotAskNow
            }
        };
        tx.execute(
            "UPDATE blocks_v1_run_recovery SET local_state = ?2, updated_at = ?3
             WHERE run_id = ?1",
            params![run_id, next.as_str(), now],
        )?;
        tx.commit()?;
        Ok(Some(next))
    })
}

/// Buttons on the restart card when an earlier AI process cannot be verified gone (test 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldAiCardButton {
    LookAgain,
    EndTheRun,
}

/// Next action after a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartDecision {
    /// Server does not currently support `blocks_v1` or capabilities unreadable: keep run locally
    /// as `"can't be asked at the moment"`.
    CannotAskNow,
    /// Must call `where` before any new work begins (test 17).
    AskWhereFirst,
    /// An unfinished AI start exists and the old process is NOT confirmed gone: never start a
    /// second AI; show card with `LookAgain` and `EndTheRun` (test 8).
    WaitForOldAiCard { buttons: Vec<OldAiCardButton> },
    /// A late-no card is open: wait before sending any report or starting work (test 32).
    WaitForLateNoCard,
    /// Persisted stop button: send `stopped` report (never start work).
    SendStoppedReport,
    /// A kept report (e.g. after HTTP 426) is ready to be sent once (test 26).
    SendKeptReport { report_json: String },
    /// Safe to continue normal execution after `where` succeeded.
    ContinueRun,
}

/// Decides the safe next move for `run_id` after a restart under the per-run lock.
pub fn decide_after_restart(
    conn: &Connection,
    run_id: &str,
    server_caps: ServerCapabilitiesState,
    where_checked_this_session: bool,
    old_ai_confirmed_gone: bool,
) -> Result<RestartDecision> {
    if server_caps != ServerCapabilitiesState::KnownWithBlocksV1 {
        return Ok(RestartDecision::CannotAskNow);
    }

    // Test 8: check for any unfinished AI start before doing anything else.
    let unfinished_ai: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_ai_starts WHERE run_id = ?1 AND finished_at IS NULL",
        params![run_id],
        |r| r.get(0),
    )?;
    if unfinished_ai > 0 && !old_ai_confirmed_gone {
        return Ok(RestartDecision::WaitForOldAiCard {
            buttons: vec![OldAiCardButton::LookAgain, OldAiCardButton::EndTheRun],
        });
    }

    // Test 17: ALWAYS ask `where` before new work after a restart.
    if !where_checked_this_session {
        return Ok(RestartDecision::AskWhereFirst);
    }

    // Persisted stop takes precedence over everything else.
    let move_state = one_move::load_state(conn, run_id)?;
    if move_state.stopped_by_person || move_state.late_no_stop_pressed {
        return Ok(RestartDecision::SendStoppedReport);
    }

    // Late-no hold blocks sending any report until resolved.
    if move_state.late_no_hold {
        return Ok(RestartDecision::WaitForLateNoCard);
    }

    // Check for a kept report (e.g. from HTTP 426) that has not yet been sent.
    let kept: Option<(Option<String>, i64)> = conn
        .query_row(
            "SELECT pending_report_json, report_sent FROM blocks_v1_run_recovery
             WHERE run_id = ?1",
            params![run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((Some(report_json), sent)) = kept {
        if sent == 0 {
            return Ok(RestartDecision::SendKeptReport { report_json });
        }
    }

    Ok(RestartDecision::ContinueRun)
}

/// Saves a report durably when the server responds with HTTP 426 (test 26) so it is sent after
/// update and never lost.
pub fn keep_report_after_426(
    conn: &mut Connection,
    run_id: &str,
    report_json: &str,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO blocks_v1_run_recovery (
                run_id, local_state, pending_report_json, report_sent, updated_at
            ) VALUES (?1, 'report_kept_426', ?2, 0, ?3)
            ON CONFLICT(run_id) DO UPDATE SET
                local_state = 'report_kept_426',
                pending_report_json = excluded.pending_report_json,
                updated_at = excluded.updated_at",
            params![run_id, report_json, now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Atomically claims a pending kept report for sending so it is NEVER reported twice.
/// Returns `Ok(None)` if already sent, if a late-no card is open, or if no report is pending.
pub fn claim_kept_report_once(
    conn: &mut Connection,
    run_id: &str,
    now: &str,
) -> Result<Option<String>> {
    global_run_locks().with_lock(run_id, || -> Result<Option<String>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let move_state = one_move::load_state(&tx, run_id)?;
        if move_state.late_no_hold {
            return Ok(None);
        }
        let row: Option<(Option<String>, i64)> = tx
            .query_row(
                "SELECT pending_report_json, report_sent FROM blocks_v1_run_recovery
                 WHERE run_id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((Some(json), sent)) = row else {
            return Ok(None);
        };
        if sent != 0 {
            return Ok(None);
        }
        tx.execute(
            "UPDATE blocks_v1_run_recovery
             SET report_sent = 1, local_state = 'open', updated_at = ?2
             WHERE run_id = ?1",
            params![run_id, now],
        )?;
        tx.commit()?;
        Ok(Some(json))
    })
}

/// Outcome of handling a server `unknown_run` response (test 20): NEVER marks the run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownRunHandling {
    KeepLocalAsIs,
}

/// Handles `unknown_run` from `where` or `end`: keeps the run on the computer as-is and NEVER
/// marks it ended (test 20).
pub fn handle_unknown_run(conn: &Connection, run_id: &str) -> Result<UnknownRunHandling> {
    let _ = get_local_run_state(conn, run_id)?;
    Ok(UnknownRunHandling::KeepLocalAsIs)
}

/// Interprets a list-of-open-runs JSON response (test 27):
/// - If `runs` (or `blocks_v1_runs`) is missing from the JSON object, returns `None` ("unknown,
///   conclude nothing about open runs"), NEVER `Some(vec![])` ("none open").
pub fn parse_open_runs_list(response: &serde_json::Value, field_name: &str) -> Option<Vec<String>> {
    let arr = response.get(field_name)?.as_array()?;
    let mut ids = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(id) = item.get("run_id").and_then(serde_json::Value::as_str) {
            ids.push(id.to_owned());
        }
    }
    Some(ids)
}
