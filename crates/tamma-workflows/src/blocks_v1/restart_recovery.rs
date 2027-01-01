//! Guarantee 14 (`after-a-restart`) and server-capability compatibility:
//!
//! Rules enforced here:
//! - After a restart, ALWAYS ask `where` before beginning any new work (test 17).
//! - If a prior AI start has not finished and the old AI process is NOT confirmed gone, NEVER
//!   start a second AI: show a card with `LookAgain` and `EndTheRun` (test 8).
//! - After a restart, if files changed while a check ran (`invalidate_stale_checks_after_restart`),
//!   void the check result and open an `OpenPointKind::Check` point before using it (test 9).
//! - HTTP 426 on `report`: keep the report durably (`pending`) and retry after update; never send
//!   while a late-no card is open or after a stop; only mark `sent` after server acceptance so a
//!   crash or repeated 426 never loses the report, while preventing concurrent double-sends
//!   (tests 26 & 32).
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

use crate::error::{Result, WorkflowError};

use super::one_move::{self, global_run_locks};
use super::SUPPORTED_BLOCKS_V1_PIECE;

/// Ensures `blocks_v1_run_recovery` and `blocks_v1_sent_starts` tables exist.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_run_recovery (
            run_id TEXT PRIMARY KEY,
            local_state TEXT NOT NULL,
            pending_report_json TEXT,
            report_status TEXT NOT NULL DEFAULT 'none',
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_sent_starts (
            work_key TEXT NOT NULL,
            flow TEXT NOT NULL,
            account_id TEXT NOT NULL DEFAULT '',
            run_id TEXT NOT NULL,
            cleared INTEGER NOT NULL DEFAULT 0,
            request_json TEXT,
            sent_at TEXT NOT NULL,
            PRIMARY KEY (work_key, flow, account_id)
        );",
    )?;
    // Migrate earlier installations whose `blocks_v1_sent_starts` lacked `work_key`, `request_json`,
    // or per-account `account_id` scoping (BB10).
    let mut existing_cols = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_sent_starts)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            existing_cols.insert(col?);
        }
    }
    if !existing_cols.contains("work_key") {
        conn.execute_batch(
            "DROP TABLE blocks_v1_sent_starts;
            CREATE TABLE blocks_v1_sent_starts (
                work_key TEXT NOT NULL,
                flow TEXT NOT NULL,
                account_id TEXT NOT NULL DEFAULT '',
                run_id TEXT NOT NULL,
                cleared INTEGER NOT NULL DEFAULT 0,
                request_json TEXT,
                sent_at TEXT NOT NULL,
                PRIMARY KEY (work_key, flow, account_id)
            );",
        )?;
    } else if !existing_cols.contains("account_id") {
        let has_req = existing_cols.contains("request_json");
        let has_meta_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master
                 WHERE type = 'table' AND name = 'blocks_v1_run_local_meta'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        let acct_expr = if has_meta_table {
            "COALESCE((SELECT m.account_id FROM blocks_v1_run_local_meta m WHERE m.run_id = blocks_v1_sent_starts.run_id), '')"
        } else {
            "''"
        };
        let req_expr = if has_req { "request_json" } else { "NULL" };
        conn.execute_batch(&format!(
            "BEGIN IMMEDIATE;
            CREATE TABLE blocks_v1_sent_starts_new (
                work_key TEXT NOT NULL,
                flow TEXT NOT NULL,
                account_id TEXT NOT NULL DEFAULT '',
                run_id TEXT NOT NULL,
                cleared INTEGER NOT NULL DEFAULT 0,
                request_json TEXT,
                sent_at TEXT NOT NULL,
                PRIMARY KEY (work_key, flow, account_id)
            );
            INSERT INTO blocks_v1_sent_starts_new (work_key, flow, account_id, run_id, cleared, request_json, sent_at)
            SELECT work_key, flow, {acct_expr}, run_id, cleared, {req_expr}, sent_at FROM blocks_v1_sent_starts;
            DROP TABLE blocks_v1_sent_starts;
            ALTER TABLE blocks_v1_sent_starts_new RENAME TO blocks_v1_sent_starts;
            COMMIT;"
        ))?;
    } else if !existing_cols.contains("request_json") {
        let _ = conn.execute(
            "ALTER TABLE blocks_v1_sent_starts ADD COLUMN request_json TEXT",
            [],
        );
    }
    Ok(())
}

/// One unresolved start whose HTTP reply has not yet produced a persisted run (U6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSentStart {
    pub work_key: String,
    pub flow: String,
    pub run_id: String,
    pub request_json: Option<String>,
}

/// Durably records BEFORE `POST /v1/runs/start` goes out that a start for `(work_key, flow)` with
/// `run_id` and serialized `request_json` has been sent (U6).
///
/// If an unresolved (`cleared = 0`) start already exists for `(work_key, flow)`, returns that
/// existing `run_id` without creating a duplicate so a second start press shows/retries the same
/// run instead of failing with a conflict.
pub fn record_start_sent_with_request(
    conn: &mut Connection,
    work_key: &str,
    flow: &str,
    run_id: &str,
    request_json: Option<&str>,
    now: &str,
) -> Result<String> {
    record_start_sent_with_request_for_account(
        conn,
        work_key,
        flow,
        None,
        run_id,
        request_json,
        now,
    )
}

/// Account-scoped variant of [`record_start_sent_with_request`] (BB10): a pending start of
/// another account never blocks this account's start and never names another account's `run_id`.
pub fn record_start_sent_with_request_for_account(
    conn: &mut Connection,
    work_key: &str,
    flow: &str,
    account_id: Option<&str>,
    run_id: &str,
    request_json: Option<&str>,
    now: &str,
) -> Result<String> {
    let acct = account_id.map(str::trim).unwrap_or("");
    let lock_key = format!("work:{work_key}:{flow}:{acct}");
    global_run_locks().with_lock(&lock_key, || -> Result<String> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, i64, Option<String>)> = tx
            .query_row(
                "SELECT run_id, cleared, request_json FROM blocks_v1_sent_starts
                 WHERE work_key = ?1 AND flow = ?2 AND account_id = ?3",
                params![work_key, flow, acct],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((prev_run_id, cleared, prev_req)) = existing {
            if cleared == 0 {
                if prev_req.is_none() && request_json.is_some() && prev_run_id == run_id {
                    tx.execute(
                        "UPDATE blocks_v1_sent_starts
                         SET request_json = ?4, sent_at = ?5
                         WHERE work_key = ?1 AND flow = ?2 AND account_id = ?3 AND run_id = ?6",
                        params![work_key, flow, acct, request_json, now, run_id],
                    )?;
                    tx.commit()?;
                }
                return Ok(prev_run_id);
            }
        }
        tx.execute(
            "INSERT INTO blocks_v1_sent_starts (work_key, flow, account_id, run_id, cleared, request_json, sent_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)
             ON CONFLICT(work_key, flow, account_id) DO UPDATE SET
                 run_id = excluded.run_id,
                 cleared = 0,
                 request_json = excluded.request_json,
                 sent_at = excluded.sent_at
             WHERE blocks_v1_sent_starts.cleared = 1",
            params![work_key, flow, acct, run_id, request_json, now],
        )?;
        tx.commit()?;
        Ok(run_id.to_owned())
    })
}

/// Looks up an unresolved (`cleared = 0`) sent start for `(work_key, flow)`, if any (U6).
/// Read-only so IPC can reuse an existing pending `run_id` without pre-recording a new start
/// before `was_ever_sent` is checked.
pub fn find_pending_sent_start(
    conn: &Connection,
    work_key: &str,
    flow: &str,
) -> Result<Option<PendingSentStart>> {
    let row = conn
        .query_row(
            "SELECT work_key, flow, run_id, request_json
             FROM blocks_v1_sent_starts
             WHERE work_key = ?1 AND flow = ?2 AND cleared = 0",
            params![work_key, flow],
            |r| {
                Ok(PendingSentStart {
                    work_key: r.get(0)?,
                    flow: r.get(1)?,
                    run_id: r.get(2)?,
                    request_json: r.get(3)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

/// Lists unresolved sent starts without a saved block so the caretaker can retry them with the
/// EXACT SAME `run_id` (U6 & BB7: pending starts = those without a saved block, whatever else is
/// known of the run — e.g. after a start mismatch card is answered with `"Look again"`).
pub fn list_pending_sent_starts(conn: &Connection) -> Result<Vec<PendingSentStart>> {
    let has_exp_table: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master
             WHERE type = 'table' AND name = 'blocks_v1_run_expectations'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let sql = if has_exp_table {
        "SELECT s.work_key, s.flow, s.run_id, s.request_json
         FROM blocks_v1_sent_starts s
         WHERE s.cleared = 0
           AND NOT EXISTS (
               SELECT 1 FROM blocks_v1_run_expectations e
               WHERE e.run_id = s.run_id AND e.current_block_json IS NOT NULL
           )
         ORDER BY s.sent_at ASC"
    } else {
        "SELECT s.work_key, s.flow, s.run_id, s.request_json
         FROM blocks_v1_sent_starts s
         WHERE s.cleared = 0
           AND NOT EXISTS (
               SELECT 1 FROM blocks_v1_run_recovery r WHERE r.run_id = s.run_id
           )
         ORDER BY s.sent_at ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        Ok(PendingSentStart {
            work_key: r.get(0)?,
            flow: r.get(1)?,
            run_id: r.get(2)?,
            request_json: r.get(3)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Lists all non-ended `run_id`s in `blocks_v1_run_recovery` for the daemon caretaker (U3).
pub fn list_open_run_ids(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT run_id FROM blocks_v1_run_recovery
         WHERE local_state != 'ended'
         ORDER BY updated_at ASC",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Durably records BEFORE `POST /v1/runs/start` goes out that a start for `(work_key, flow)` with
/// `run_id` has been sent once. Survives restarts so an already-sent start never falls back to the
/// old way — even under a new `run_id` — until the person ends it or the server clearly refuses it.
///
/// Refuses to overwrite a different unresolved (`cleared = 0`) `run_id` for the same `(work_key, flow)`.
pub fn record_start_sent(
    conn: &mut Connection,
    work_key: &str,
    flow: &str,
    run_id: &str,
    now: &str,
) -> Result<()> {
    let lock_key = format!("work:{work_key}:{flow}");
    global_run_locks().with_lock(&lock_key, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, i64)> = tx
            .query_row(
                "SELECT run_id, cleared FROM blocks_v1_sent_starts
                 WHERE work_key = ?1 AND flow = ?2",
                params![work_key, flow],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((prev_run_id, cleared)) = existing {
            if cleared == 0 {
                if prev_run_id == run_id {
                    return Ok(());
                }
                return Err(WorkflowError::invalid(format!(
                    "an unresolved sent start already exists for ({work_key}, {flow})"
                )));
            }
        }
        tx.execute(
            "INSERT INTO blocks_v1_sent_starts (work_key, flow, account_id, run_id, cleared, sent_at)
             VALUES (?1, ?2, '', ?3, 0, ?4)
             ON CONFLICT(work_key, flow, account_id) DO UPDATE SET
                 run_id = excluded.run_id,
                 cleared = 0,
                 sent_at = excluded.sent_at
             WHERE blocks_v1_sent_starts.cleared = 1",
            params![work_key, flow, run_id, now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Marks an unresolved sent start for `(work_key, flow, run_id)` as cleared after the person
/// explicitly ends it or the server gives a clear refusal. Scoped to `run_id` so a stale clearance
/// can never clear a newer start.
pub fn clear_sent_start(
    conn: &mut Connection,
    work_key: &str,
    flow: &str,
    run_id: &str,
    now: &str,
) -> Result<()> {
    let lock_key = format!("work:{work_key}:{flow}");
    global_run_locks().with_lock(&lock_key, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE blocks_v1_sent_starts
             SET cleared = 1, sent_at = ?4
             WHERE work_key = ?1 AND flow = ?2 AND run_id = ?3",
            params![work_key, flow, run_id, now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Clears any unresolved sent start for `run_id` inside an existing transaction when the run
/// finishes or ends so subsequent runs of the same `(work_key, flow)` are not blocked.
pub fn clear_sent_start_by_run_id_in_tx(tx: &Connection, run_id: &str, now: &str) -> Result<()> {
    tx.execute(
        "UPDATE blocks_v1_sent_starts
         SET cleared = 1, sent_at = ?2
         WHERE run_id = ?1 AND cleared = 0",
        params![run_id, now],
    )?;
    Ok(())
}

/// Returns `true` if `run_id` has an unresolved sent start persisted on disk.
pub fn was_start_ever_sent(conn: &Connection, run_id: &str) -> Result<bool> {
    let row: Option<String> = conn
        .query_row(
            "SELECT run_id FROM blocks_v1_sent_starts WHERE run_id = ?1 AND cleared = 0",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.is_some())
}

/// Returns `true` if `(work_key, flow)` has an unresolved sent start persisted on disk.
pub fn has_unresolved_sent_start(conn: &Connection, work_key: &str, flow: &str) -> Result<bool> {
    let row: Option<String> = conn
        .query_row(
            "SELECT run_id FROM blocks_v1_sent_starts
             WHERE work_key = ?1 AND flow = ?2 AND cleared = 0",
            params![work_key, flow],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.is_some())
}

/// Returns `true` ONLY when `(work_key, flow)` may start the old way:
/// - NEVER if `has_unresolved_sent_start(conn, work_key, flow)` is `true` (not after switch-off,
///   not when `blocks_v1` disappears from capabilities, not after a restart, and not under a
///   fresh `run_id` for the same work).
/// - NEVER if the flow's catalog entry has a `form_version`.
pub fn may_start_old_way(
    conn: &Connection,
    work_key: &str,
    flow: &str,
    catalog_entry_has_form_version: bool,
) -> Result<bool> {
    if catalog_entry_has_form_version {
        return Ok(false);
    }
    Ok(!has_unresolved_sent_start(conn, work_key, flow)?)
}

/// Server's current `blocks_v1` capability state, read fresh per connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerCapabilitiesState {
    KnownWithBlocksV1,
    KnownWithoutBlocksV1,
    Unreadable,
}

/// Whether the app may offer or start a `blocks.v1` flow for a given `supported_piece` and
/// server capability state.
pub const fn can_offer_or_start_blocks_v1_for_piece(
    supported_piece: u32,
    server_caps: ServerCapabilitiesState,
) -> bool {
    supported_piece >= 1 && matches!(server_caps, ServerCapabilitiesState::KnownWithBlocksV1)
}

/// Whether the app may offer or start a `blocks.v1` flow given the current server capability
/// state and `SUPPORTED_BLOCKS_V1_PIECE`.
pub const fn can_offer_or_start_blocks_v1(server_caps: ServerCapabilitiesState) -> bool {
    can_offer_or_start_blocks_v1_for_piece(SUPPORTED_BLOCKS_V1_PIECE, server_caps)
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

/// Registers or updates an open local run in `blocks_v1_run_recovery` inside an existing
/// transaction.
pub fn upsert_local_run_in_tx(
    tx: &Connection,
    run_id: &str,
    state: LocalRunState,
    now: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO blocks_v1_run_recovery (
            run_id, local_state, pending_report_json, report_status, updated_at
        ) VALUES (?1, ?2, NULL, 'none', ?3)
        ON CONFLICT(run_id) DO UPDATE SET
            local_state = excluded.local_state,
            updated_at = excluded.updated_at",
        params![run_id, state.as_str(), now],
    )?;
    Ok(())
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
        upsert_local_run_in_tx(&tx, run_id, state, now)?;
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
/// Never concludes the run ended or missing, and never clears `report_status`.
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
    /// Persisted Stop button press: ONLY `end` goes out (never start work, never send a report).
    SendEnd,
    /// Persisted "Stop it" on the late-no card: report `stopped` for the open block (CONTRACT line 98).
    SendStoppedReport,
    /// A kept report (e.g. after HTTP 426) is ready to be sent (test 26).
    SendKeptReport { report_json: String },
    /// Safe to continue normal execution after `where` succeeded.
    ContinueRun,
}

/// Decides the safe next move for `run_id` after a restart under the per-run lock and a single
/// consistent transaction snapshot.
pub fn decide_after_restart(
    conn: &mut Connection,
    run_id: &str,
    server_caps: ServerCapabilitiesState,
    where_checked_this_session: bool,
    old_ai_confirmed_gone: bool,
) -> Result<RestartDecision> {
    if server_caps != ServerCapabilitiesState::KnownWithBlocksV1 {
        return Ok(RestartDecision::CannotAskNow);
    }

    global_run_locks().with_lock(run_id, || -> Result<RestartDecision> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;

        // Test 8: check for any unfinished AI start before doing anything else.
        let unfinished_ai: i64 = tx.query_row(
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

        // Single source of truth for stop / late-no / pending-report routing (`one_move::next_outbound_action`).
        let move_state = one_move::load_state(&tx, run_id)?;
        match one_move::next_outbound_action(&move_state) {
            one_move::OutboundAction::SendEnd => return Ok(RestartDecision::SendEnd),
            one_move::OutboundAction::SendStoppedReport => {
                return Ok(RestartDecision::SendStoppedReport);
            }
            one_move::OutboundAction::HoldForLateNoCard => {
                return Ok(RestartDecision::WaitForLateNoCard);
            }
            one_move::OutboundAction::SendSavedReport(report_json) => {
                return Ok(RestartDecision::SendKeptReport { report_json });
            }
            one_move::OutboundAction::None => {}
        }

        // Check for a kept report (e.g. from HTTP 426) that has not yet been confirmed sent.
        let kept: Option<(Option<String>, String)> = tx
            .query_row(
                "SELECT pending_report_json, report_status FROM blocks_v1_run_recovery
                 WHERE run_id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((Some(report_json), status)) = kept {
            if status == "pending" || status == "in_flight" {
                return Ok(RestartDecision::SendKeptReport { report_json });
            }
        }

        Ok(RestartDecision::ContinueRun)
    })
}

/// Invalidates any recorded `passed` check result for `(run_id, item_key)` whose work item
/// digest changed while the check ran or across a restart (test 9).
///
/// Updates matching check rows to `status = 'not_done'` and opens a durable `OpenPointKind::Check`
/// point for each voided check in the same `IMMEDIATE` transaction, returning the list of voided
/// `check_step_id`s.
pub fn invalidate_stale_checks_after_restart(
    conn: &mut Connection,
    run_id: &str,
    item_key: &str,
    started_digest: &str,
    live_digest: &str,
    live_version: u32,
    now: &str,
) -> Result<Vec<String>> {
    if !started_digest.trim().is_empty()
        && !live_digest.trim().is_empty()
        && started_digest == live_digest
    {
        return Ok(Vec::new());
    }

    global_run_locks().with_lock(run_id, || -> Result<Vec<String>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stale_steps: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT check_step_id FROM blocks_v1_check_results
                 WHERE run_id = ?1 AND item_key = ?2 AND status = 'passed'",
            )?;
            let rows = stmt
                .query_map(params![run_id, item_key], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            rows
        };

        for step_id in &stale_steps {
            tx.execute(
                "UPDATE blocks_v1_check_results
                 SET status = 'not_done', recorded_at = ?4
                 WHERE run_id = ?1 AND item_key = ?2 AND check_step_id = ?3",
                params![run_id, item_key, step_id, now],
            )?;
            let point_id = format!("check:{item_key}:{step_id}");
            tx.execute(
                "INSERT OR REPLACE INTO blocks_v1_open_points (
                    run_id, point_id, kind, reason, subject_key, subject_version,
                    settled_for_version, settled_for_good, showable, created_at
                ) VALUES (?1, ?2, 'check', ?3, ?4, ?5, NULL, 0, 1, ?6)",
                params![
                    run_id,
                    point_id,
                    format!("check `{step_id}` voided after restart because `{item_key}` changed"),
                    item_key,
                    i64::from(live_version),
                    now,
                ],
            )?;
        }

        tx.commit()?;
        Ok(stale_steps)
    })
}

/// Saves a report durably when the server responds with HTTP 426 (test 26) so it is sent after
/// update and never lost. Explicitly resets `report_status = 'pending'` so repeated 426s or later
/// reports remain claimable.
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
                run_id, local_state, pending_report_json, report_status, updated_at
            ) VALUES (?1, 'report_kept_426', ?2, 'pending', ?3)
            ON CONFLICT(run_id) DO UPDATE SET
                local_state = 'report_kept_426',
                pending_report_json = excluded.pending_report_json,
                report_status = 'pending',
                updated_at = excluded.updated_at",
            params![run_id, report_json, now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Atomically claims a kept report for transmission (`pending` -> `in_flight`), preventing
/// concurrent double-sends while preserving recoverability if transmission fails or returns 426.
///
/// Pass `allow_reclaim_in_flight = true` ONLY after a restart once `where` has confirmed the
/// server did not accept the interrupted report.
///
/// Returns `Ok(None)` if a stop is persisted, a late-no card is open, or no claimable report exists.
pub fn claim_kept_report_once(
    conn: &mut Connection,
    run_id: &str,
    allow_reclaim_in_flight: bool,
    now: &str,
) -> Result<Option<String>> {
    global_run_locks().with_lock(run_id, || -> Result<Option<String>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let move_state = one_move::load_state(&tx, run_id)?;
        if move_state.stopped_by_person
            || move_state.late_no_stop_pressed
            || move_state.late_no_hold
        {
            return Ok(None);
        }
        let row: Option<(Option<String>, String)> = tx
            .query_row(
                "SELECT pending_report_json, report_status FROM blocks_v1_run_recovery
                 WHERE run_id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((Some(json), status)) = row else {
            return Ok(None);
        };
        let claimable = status == "pending" || (allow_reclaim_in_flight && status == "in_flight");
        if !claimable {
            return Ok(None);
        }
        tx.execute(
            "UPDATE blocks_v1_run_recovery
             SET report_status = 'in_flight', updated_at = ?2
             WHERE run_id = ?1",
            params![run_id, now],
        )?;
        tx.commit()?;
        Ok(Some(json))
    })
}

/// Marks an in-flight kept report as confirmed sent by the server (`in_flight` -> `sent`) so it
/// will never be sent again.
pub fn confirm_kept_report_sent(conn: &mut Connection, run_id: &str, now: &str) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE blocks_v1_run_recovery
             SET report_status = 'sent', local_state = 'open', updated_at = ?2
             WHERE run_id = ?1 AND report_status = 'in_flight'",
            params![run_id, now],
        )?;
        tx.commit()?;
        Ok(())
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
