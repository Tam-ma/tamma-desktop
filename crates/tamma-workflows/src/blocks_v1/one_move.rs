//! Guarantee 4 (`one-move`): single per-run lock and durable state machine enforcing the fixed
//! seven-event priority order (`stop`, `taken_back`, `no`, `message_or_change`, `yes`, `result`,
//! `report`), durable report-before-send, stop-before-start/report handling, and the late-no
//! `"begun"` border (`not_begun` vs `begun` with durable `late_no_hold`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::error::Result;

static GLOBAL_RUN_LOCKS: OnceLock<RunLocks> = OnceLock::new();

/// Returns the process-wide per-run lock registry used by all `one_move` state transitions.
pub fn global_run_locks() -> &'static RunLocks {
    GLOBAL_RUN_LOCKS.get_or_init(RunLocks::new)
}

/// Per-run mutex registry ensuring all state transitions for a run serialize under one lock.
#[derive(Debug, Default)]
pub struct RunLocks {
    inner: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl RunLocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `f` while holding the exclusive per-run lock for `run_id`.
    pub fn with_lock<T>(&self, run_id: &str, f: impl FnOnce() -> T) -> T {
        let lock = {
            let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(run_id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        f()
    }
}

fn with_immediate_tx<T>(
    conn: &mut Connection,
    run_id: &str,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    })
}

/// Priority order of the seven events under one per-run lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventPriority {
    Stop = 1,
    TakenBack = 2,
    No = 3,
    MessageOrChangedContent = 4,
    Yes = 5,
    Result = 6,
    Report = 7,
}

/// Whether the onward step after the last answered question has already begun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BegunState {
    /// Neither AI start written, nor action sent, nor report possibly taken by server.
    NotBegun,
    /// An AI start was written to disk (even if the process has not launched yet).
    AiStartWritten { step_id: String },
    /// A block report may have gone out to the server (in-flight or accepted).
    ReportMayHaveGoneOut { block_id: String },
    /// The run itself was already reported as finished.
    RunAlreadyFinished,
}

/// Durable per-run coordination state persisted in `blocks_v1_run_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunMoveState {
    pub run_id: String,
    /// True once the person pressed the Stop button; after this ONLY `end` is ever sent.
    pub stopped_by_person: bool,
    /// True when `end` received `unknown_run` after a stop-before-start: re-check `where` and
    /// open-runs list on reconnect and end the run if it appears.
    pub needs_where_recheck: bool,
    /// Saved block report waiting to be sent (persisted BEFORE sending).
    pub pending_report: Option<String>,
    /// True once `pending_report` has been transmitted (may have reached the server).
    pub report_in_flight: bool,
    /// Current `"begun"` border for the last onward answer.
    pub begun: BegunState,
    /// Durable hold open when a late `no` arrived after `begun` (survives restarts; blocks any
    /// new step/block and holds reports until the person chooses "Stop it" or "Let it finish").
    pub late_no_hold: bool,
    /// True when the person pressed "Stop it" while a report was in flight; keeps its meaning
    /// across restarts and even if the server later refuses the report (`stopped` goes out).
    pub late_no_stop_pressed: bool,
    /// Block number for which a report may have gone out (never cleared by an AI start in a later
    /// block, S1).
    pub report_may_be_out_block: Option<u64>,
    /// True once any send attempt of the current report had no clear answer (timeout/network);
    /// only when `false` can a clear refusal treat the report as surely never sent (S3).
    pub report_had_uncertain_send: bool,
    /// Pending message that arrived while a report was in flight (waits for server answer ->
    /// open in next block, or kept as a draft if the run ended).
    pub pending_message: Option<String>,
    /// Draft message kept when a message crossed the end of a run (never auto-starts a new run).
    pub draft_message: Option<String>,
}

/// Outcome of handling a late `no` under the per-run lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateNoOutcome {
    /// Step had not begun yet: the saved yes is voided, any unsent/refused report is taken back,
    /// and the run returns to the question with the `no`.
    RevertedToQuestionWithNo,
    /// Step had already begun: nothing new starts, `late_no_hold` is persisted, and the person is
    /// shown "Stop it" / "Let it finish".
    HeldForPersonDecision { what_begun: BegunState },
}

/// Next outbound server action decided after opening or waking a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundAction {
    /// Send `end` (always wins after `stopped_by_person`, i.e. the Stop button).
    SendEnd,
    /// Send a `stopped` report for the open block ("Stop it" on the late-no card, CONTRACT line 98).
    SendStoppedReport,
    /// Wait while the late-no card is open (no report sent, no step started).
    HoldForLateNoCard,
    /// Send the saved `pending_report`.
    SendSavedReport(String),
    /// Nothing outbound pending.
    None,
}

/// Ensures the `blocks_v1_run_state` table exists.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_run_state (
            run_id TEXT PRIMARY KEY,
            stopped_by_person INTEGER NOT NULL DEFAULT 0,
            needs_where_recheck INTEGER NOT NULL DEFAULT 0,
            pending_report TEXT,
            report_in_flight INTEGER NOT NULL DEFAULT 0,
            begun_kind TEXT NOT NULL DEFAULT 'not_begun',
            begun_target TEXT,
            late_no_hold INTEGER NOT NULL DEFAULT 0,
            late_no_stop_pressed INTEGER NOT NULL DEFAULT 0,
            report_may_be_out_block INTEGER,
            report_had_uncertain_send INTEGER NOT NULL DEFAULT 0,
            pending_message TEXT,
            draft_message TEXT,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_report_messages (
            msg_id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            text TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_blocks_v1_report_messages_run
            ON blocks_v1_report_messages (run_id, created_at);",
    )?;
    let mut cols = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_run_state)")?;
        let iter = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for c in iter {
            cols.insert(c?);
        }
    }
    if !cols.contains("report_may_be_out_block") {
        conn.execute(
            "ALTER TABLE blocks_v1_run_state ADD COLUMN report_may_be_out_block INTEGER",
            [],
        )?;
    }
    if !cols.contains("report_had_uncertain_send") {
        conn.execute(
            "ALTER TABLE blocks_v1_run_state ADD COLUMN report_had_uncertain_send INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

/// Loads (or initializes default) durable [`RunMoveState`] for `run_id`.
pub fn load_state(conn: &Connection, run_id: &str) -> Result<RunMoveState> {
    let row = conn
        .query_row(
            "SELECT stopped_by_person, needs_where_recheck, pending_report, report_in_flight,
                    begun_kind, begun_target, late_no_hold, late_no_stop_pressed,
                    report_may_be_out_block, report_had_uncertain_send,
                    pending_message, draft_message
             FROM blocks_v1_run_state WHERE run_id = ?1",
            [run_id],
            |r| {
                let begun_kind: String = r.get(4)?;
                let begun_target: Option<String> = r.get(5)?;
                let begun = match begun_kind.as_str() {
                    "ai_start_written" => BegunState::AiStartWritten {
                        step_id: begun_target.unwrap_or_default(),
                    },
                    "report_may_have_gone_out" => BegunState::ReportMayHaveGoneOut {
                        block_id: begun_target.unwrap_or_default(),
                    },
                    "run_already_finished" => BegunState::RunAlreadyFinished,
                    _ => BegunState::NotBegun,
                };
                let rmbo: Option<i64> = r.get(8)?;
                Ok(RunMoveState {
                    run_id: run_id.to_owned(),
                    stopped_by_person: r.get::<_, i64>(0)? != 0,
                    needs_where_recheck: r.get::<_, i64>(1)? != 0,
                    pending_report: r.get(2)?,
                    report_in_flight: r.get::<_, i64>(3)? != 0,
                    begun,
                    late_no_hold: r.get::<_, i64>(6)? != 0,
                    late_no_stop_pressed: r.get::<_, i64>(7)? != 0,
                    report_may_be_out_block: rmbo.and_then(|n| u64::try_from(n).ok()),
                    report_had_uncertain_send: r.get::<_, i64>(9)? != 0,
                    pending_message: r.get(10)?,
                    draft_message: r.get(11)?,
                })
            },
        )
        .optional()?;
    Ok(row.unwrap_or_else(|| RunMoveState {
        run_id: run_id.to_owned(),
        stopped_by_person: false,
        needs_where_recheck: false,
        pending_report: None,
        report_in_flight: false,
        begun: BegunState::NotBegun,
        late_no_hold: false,
        late_no_stop_pressed: false,
        report_may_be_out_block: None,
        report_had_uncertain_send: false,
        pending_message: None,
        draft_message: None,
    }))
}

/// Persists [`RunMoveState`] atomically in `conn`.
pub fn save_state(conn: &Connection, st: &RunMoveState, now: &str) -> Result<()> {
    let (begun_kind, begun_target) = match &st.begun {
        BegunState::NotBegun => ("not_begun", None),
        BegunState::AiStartWritten { step_id } => ("ai_start_written", Some(step_id.as_str())),
        BegunState::ReportMayHaveGoneOut { block_id } => {
            ("report_may_have_gone_out", Some(block_id.as_str()))
        }
        BegunState::RunAlreadyFinished => ("run_already_finished", None),
    };
    let rmbo = st
        .report_may_be_out_block
        .and_then(|n| i64::try_from(n).ok());
    conn.execute(
        "INSERT INTO blocks_v1_run_state (
            run_id, stopped_by_person, needs_where_recheck, pending_report, report_in_flight,
            begun_kind, begun_target, late_no_hold, late_no_stop_pressed,
            report_may_be_out_block, report_had_uncertain_send,
            pending_message, draft_message, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
        ON CONFLICT(run_id) DO UPDATE SET
            stopped_by_person = excluded.stopped_by_person,
            needs_where_recheck = excluded.needs_where_recheck,
            pending_report = excluded.pending_report,
            report_in_flight = excluded.report_in_flight,
            begun_kind = excluded.begun_kind,
            begun_target = excluded.begun_target,
            late_no_hold = excluded.late_no_hold,
            late_no_stop_pressed = excluded.late_no_stop_pressed,
            report_may_be_out_block = excluded.report_may_be_out_block,
            report_had_uncertain_send = excluded.report_had_uncertain_send,
            pending_message = excluded.pending_message,
            draft_message = excluded.draft_message,
            updated_at = excluded.updated_at",
        params![
            st.run_id,
            i64::from(st.stopped_by_person),
            i64::from(st.needs_where_recheck),
            st.pending_report,
            i64::from(st.report_in_flight),
            begun_kind,
            begun_target,
            i64::from(st.late_no_hold),
            i64::from(st.late_no_stop_pressed),
            rmbo,
            i64::from(st.report_had_uncertain_send),
            st.pending_message,
            st.draft_message,
            now,
        ],
    )?;
    Ok(())
}

/// Persists a block report BEFORE transmitting it inside an immediate transaction.
/// Never overwrites a persisted person stop.
pub fn save_pending_report(
    conn: &mut Connection,
    run_id: &str,
    report_json: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        if st.stopped_by_person {
            return Ok(st);
        }
        st.pending_report = Some(report_json.to_owned());
        st.report_in_flight = false;
        st.report_had_uncertain_send = false;
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Records the Stop button press atomically inside an immediate transaction. After this,
/// `next_outbound_action` ALWAYS returns [`OutboundAction::SendEnd`] (never the saved report),
/// even after a crash and restart.
pub fn record_person_stop(conn: &mut Connection, run_id: &str, now: &str) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        st.stopped_by_person = true;
        st.pending_report = None;
        st.report_in_flight = false;
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Records that `end` returned `unknown_run` (e.g. stop before `start` was answered): marks
/// `needs_where_recheck = true` so the app checks `where` / open runs on reconnect.
pub fn record_stop_unknown_run(
    conn: &mut Connection,
    run_id: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        st.stopped_by_person = true;
        st.needs_where_recheck = true;
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Handles a late `no` against the last onward answer inside an immediate transaction.
/// When `BegunState::NotBegun`, voids the saved `yes` row (`last_question_id`) in
/// `blocks_v1_answers` and takes back any unsent report atomically.
pub fn apply_late_no(
    conn: &mut Connection,
    run_id: &str,
    last_question_id: Option<&str>,
    now: &str,
) -> Result<LateNoOutcome> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        match &st.begun {
            BegunState::NotBegun => {
                if !st.report_in_flight {
                    st.pending_report = None;
                }
                if let Some(qid) = last_question_id {
                    let has_answers: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'blocks_v1_answers'",
                        [],
                        |r| r.get(0),
                    )?;
                    if has_answers > 0 {
                        tx.execute(
                            "DELETE FROM blocks_v1_answers WHERE run_id = ?1 AND question_id = ?2",
                            params![run_id, qid],
                        )?;
                    }
                }
                save_state(tx, &st, now)?;
                Ok(LateNoOutcome::RevertedToQuestionWithNo)
            }
            other => {
                let what_begun = other.clone();
                st.late_no_hold = true;
                save_state(tx, &st, now)?;
                Ok(LateNoOutcome::HeldForPersonDecision { what_begun })
            }
        }
    })
}

/// Handles a clear server refusal of a block report (e.g. subscription ended or 426 while the
/// block is still open):
/// - Resets `report_in_flight = false`.
/// - S2: NEVER clears `late_no_hold` (only answering the open `late_no` card or ending the run
///   clears `late_no_hold`).
/// - S3: When every send attempt of this report had a clear refusal (`!report_had_uncertain_send`),
///   resets `begun = BegunState::NotBegun` and `report_may_be_out_block = None` so a later no can
///   still return to the question (if an earlier attempt had no answer, `begun` stays
///   `ReportMayHaveGoneOut`).
/// - R5: Keeps `pending_report` beside `late_no_hold` (`next_outbound_action` holds while
///   `late_no_hold` is true, so "Let it finish" still has the same report to send, also across a
///   restart; only going back to the question clears it, or "Stop it" replaces it with `stopped`).
/// - R6: When `!report_had_uncertain_send` and a `late_no` card is open for the same block,
///   rewrites that open card in the SAME transaction so its text and `"Stop it"` button reflect
///   that the server did not take the report (an earlier-block card stays unchanged).
/// - If `late_no_stop_pressed` was recorded, rewrites `pending_report` to `result: "stopped"` and
///   `state: {}`.
pub fn on_report_clearly_refused(
    conn: &mut Connection,
    run_id: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        on_report_clearly_refused_in_tx(tx, run_id, now)
    })
}

/// Transaction-scoped core of [`on_report_clearly_refused`] so callers can also promote queued
/// report-time messages in the SAME `IMMEDIATE` transaction (BB8).
pub fn on_report_clearly_refused_in_tx(
    tx: &Connection,
    run_id: &str,
    now: &str,
) -> Result<RunMoveState> {
    let mut st = load_state(tx, run_id)?;
    st.report_in_flight = false;
    if !st.report_had_uncertain_send {
        st.begun = BegunState::NotBegun;
        st.report_may_be_out_block = None;
    }
    if st.late_no_stop_pressed {
        // Ensure the pending report never retains the old non-`stopped` result or state
        // after refusal (`stopped` reports always carry `"state": {}`).
        if let Some(raw) = st.pending_report.as_deref() {
            if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(raw) {
                if let Some(obj) = parsed.as_object_mut() {
                    obj.insert("result".into(), serde_json::Value::String("stopped".into()));
                    obj.insert(
                        "state".into(),
                        serde_json::Value::Object(serde_json::Map::new()),
                    );
                    st.pending_report = Some(parsed.to_string());
                }
            }
        }
    }
    save_state(tx, &st, now)?;

    // R6: if `!report_had_uncertain_send` and a `late_no` card is open for the SAME block,
    // rewrite that card in the same transaction so the window immediately reflects that the
    // report was refused and "Stop it" goes back to the question (not end the run).
    if !st.report_had_uncertain_send {
        let has_cards_table: bool = tx
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master
                     WHERE type = 'table' AND name = 'blocks_v1_open_cards'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if has_cards_table {
            let open_late_no: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT card_id, card_display_json, buttons_json
                         FROM blocks_v1_open_cards
                         WHERE run_id = ?1 AND card_kind = 'late_no' AND answered = 0
                         ORDER BY created_at DESC, rowid DESC
                         LIMIT 1",
                    params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((card_id, disp_raw, btns_raw)) = open_late_no {
                let mut disp_val = serde_json::from_str::<serde_json::Value>(&disp_raw)
                    .unwrap_or_else(|_| serde_json::json!({}));
                let target_block: i64 = disp_val
                    .get("target_card_id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|tid| {
                        tx.query_row(
                            "SELECT block_number FROM blocks_v1_open_cards WHERE card_id = ?1",
                            params![tid],
                            |r| r.get(0),
                        )
                        .optional()
                        .ok()
                        .flatten()
                    })
                    .unwrap_or(0);
                let has_driver_table: bool = tx
                    .query_row(
                        "SELECT COUNT(*) > 0 FROM sqlite_master
                             WHERE type = 'table' AND name = 'blocks_v1_driver_state'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                let current_block: i64 = if has_driver_table {
                    tx.query_row(
                        "SELECT block_number FROM blocks_v1_driver_state WHERE run_id = ?1",
                        params![run_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(0)
                } else {
                    0
                };
                let in_earlier_block = target_block > 0 && current_block > target_block;
                if !in_earlier_block {
                    if let Some(obj) = disp_val.as_object_mut() {
                        obj.insert("report_may_be_out".into(), serde_json::Value::Bool(false));
                        obj.insert(
                            "question".into(),
                            serde_json::Value::String(
                                "The server did not take the report. What do you want to do?"
                                    .into(),
                            ),
                        );
                        obj.insert(
                                "status_line".into(),
                                serde_json::Value::String(
                                    "The server did not take the report. Stop it goes back to the question with No."
                                        .into(),
                                ),
                            );
                        if let Some(arr) = obj
                            .get_mut("buttons")
                            .and_then(serde_json::Value::as_array_mut)
                        {
                            for btn in arr {
                                if btn.get("id").and_then(serde_json::Value::as_str)
                                    == Some("stop_it")
                                {
                                    if let Some(bobj) = btn.as_object_mut() {
                                        bobj.insert(
                                            "label".into(),
                                            serde_json::Value::String("Stop it".into()),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    let mut btns_val = serde_json::from_str::<serde_json::Value>(&btns_raw)
                        .unwrap_or_else(|_| serde_json::json!([]));
                    if let Some(arr) = btns_val.as_array_mut() {
                        for btn in arr {
                            if btn.get("id").and_then(serde_json::Value::as_str) == Some("stop_it")
                            {
                                if let Some(bobj) = btn.as_object_mut() {
                                    bobj.insert(
                                        "label".into(),
                                        serde_json::Value::String("Stop it".into()),
                                    );
                                }
                            }
                        }
                    }
                    tx.execute(
                        "UPDATE blocks_v1_open_cards
                             SET card_display_json = ?2, buttons_json = ?3
                             WHERE card_id = ?1",
                        params![card_id, disp_val.to_string(), btns_val.to_string()],
                    )?;
                }
            }
        }
    }

    Ok(st)
}

/// Records that a report send attempt ended without a clear answer (network drop / 502 / timeout)
/// so a subsequent clear refusal knows the report may still have reached the server (S3).
pub fn mark_report_uncertain_send(
    conn: &mut Connection,
    run_id: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        st.report_had_uncertain_send = true;
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Appends a message arriving while a report is in flight to `blocks_v1_report_messages` (BB8:
/// a list, never overwriting an earlier queued message). When the report ends (accepted, refused,
/// 401/403/426, late-no, or `where`), call [`drain_report_messages_in_tx`] inside the same
/// transaction.
pub fn record_message_during_report(
    conn: &mut Connection,
    run_id: &str,
    message: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        let msg_id = format!("rmsg:{run_id}:{}", uuid::Uuid::new_v4());
        tx.execute(
            "INSERT INTO blocks_v1_report_messages (msg_id, run_id, text, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![msg_id, run_id, message, now],
        )?;
        st.pending_message = Some(message.to_owned());
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Atomically drains all queued report-time messages for `run_id` inside an existing `IMMEDIATE`
/// transaction (BB8):
/// - If `run_ended == true`, appends them to `st.draft_message` (never auto-starts a new run)
///   and returns `Ok(Vec::new())`.
/// - If `run_ended == false`, returns every queued `(msg_id, text)` in arrival order so the
///   caller records each one as an open wish inside the SAME transaction.
pub fn drain_report_messages_in_tx(
    tx: &Connection,
    st: &mut RunMoveState,
    run_ended: bool,
) -> Result<Vec<(String, String)>> {
    let has_table: bool = tx
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master
             WHERE type = 'table' AND name = 'blocks_v1_report_messages'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let mut messages: Vec<(String, String)> = if has_table {
        let mut stmt = tx.prepare(
            "SELECT msg_id, text FROM blocks_v1_report_messages
             WHERE run_id = ?1
             ORDER BY rowid ASC",
        )?;
        let rows = stmt
            .query_map(params![&st.run_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.execute(
            "DELETE FROM blocks_v1_report_messages WHERE run_id = ?1",
            params![&st.run_id],
        )?;
        rows
    } else {
        Vec::new()
    };
    if let Some(legacy) = st.pending_message.take() {
        if messages.is_empty() && !legacy.trim().is_empty() {
            messages.push((format!("rmsg:{}:legacy", st.run_id), legacy));
        }
    }
    if run_ended {
        if !messages.is_empty() {
            let joined: String = messages
                .into_iter()
                .map(|(_, t)| t)
                .collect::<Vec<_>>()
                .join("\n\n");
            st.draft_message = Some(match st.draft_message.take() {
                Some(prev) if !prev.trim().is_empty() => format!("{prev}\n\n{joined}"),
                _ => joined,
            });
        }
        return Ok(Vec::new());
    }
    Ok(messages)
}

/// Resolves a message that arrived while a report was in flight:
/// - If `run_ended == true`, moves the message to `draft_message` (never auto-starts a new run).
/// - If `run_ended == false`, leaves it as `pending_message` so it opens in the next block.
pub fn resolve_message_after_report(
    conn: &mut Connection,
    run_id: &str,
    run_ended: bool,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        if run_ended {
            if let Some(msg) = st.pending_message.take() {
                st.draft_message = Some(msg);
            }
        }
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Records the person pressing "Stop it" on the late-no card (CONTRACT line 98): persists the
/// serialized `stopped` block report JSON rather than sending `end`, and keeps its meaning across
/// restarts and clear refusals. If an earlier report is ALREADY in flight (`st.report_in_flight`),
/// that in-flight report is NOT overwritten — the same report continues going out until the server
/// answers it, after which `stopped` is sent for the block that is open then.
pub fn record_late_no_stop_it(
    conn: &mut Connection,
    run_id: &str,
    stopped_report_json: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        st.late_no_stop_pressed = true;
        st.late_no_hold = false;
        if !st.stopped_by_person && !st.report_in_flight {
            st.pending_report = Some(stopped_report_json.to_owned());
        }
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Records "Let it finish" on the late-no card: clears `late_no_hold` atomically so the in-flight
/// work or report can complete without starting a stop.
pub fn record_late_no_let_it_finish(
    conn: &mut Connection,
    run_id: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        st.late_no_hold = false;
        save_state(tx, &st, now)?;
        Ok(st)
    })
}

/// Durably marks `report_in_flight = true` and `begun = ReportMayHaveGoneOut` BEFORE the report
/// leaves the computer. Returns `Ok(None)` if a stop button press, an unresolved late-no hold, or
/// a missing pending report prevents transmission.
pub fn mark_report_in_flight(
    conn: &mut Connection,
    run_id: &str,
    block_id: &str,
    now: &str,
) -> Result<Option<String>> {
    with_immediate_tx(conn, run_id, |tx| {
        let mut st = load_state(tx, run_id)?;
        match next_outbound_action(&st) {
            OutboundAction::SendSavedReport(report_json) => {
                let blk_num = serde_json::from_str::<serde_json::Value>(&report_json)
                    .ok()
                    .and_then(|v| v.get("number").and_then(|n| n.as_u64()));
                // S3: if a previous send was ALREADY in flight (e.g. crashed before receiving a
                // reply), mark `report_had_uncertain_send = true` so a subsequent refusal can
                // never treat the report as surely never sent.
                if st.report_in_flight {
                    st.report_had_uncertain_send = true;
                }
                st.report_in_flight = true;
                st.begun = BegunState::ReportMayHaveGoneOut {
                    block_id: block_id.to_owned(),
                };
                if blk_num.is_some() {
                    st.report_may_be_out_block = blk_num;
                }
                save_state(tx, &st, now)?;
                Ok(Some(report_json))
            }
            OutboundAction::SendStoppedReport => {
                let Some(payload) = st.pending_report.clone() else {
                    return Ok(None);
                };
                let blk_num = serde_json::from_str::<serde_json::Value>(&payload)
                    .ok()
                    .and_then(|v| v.get("number").and_then(|n| n.as_u64()));
                if st.report_in_flight {
                    st.report_had_uncertain_send = true;
                }
                st.report_in_flight = true;
                st.begun = BegunState::ReportMayHaveGoneOut {
                    block_id: block_id.to_owned(),
                };
                if blk_num.is_some() {
                    st.report_may_be_out_block = blk_num;
                }
                save_state(tx, &st, now)?;
                Ok(Some(payload))
            }
            OutboundAction::SendEnd | OutboundAction::HoldForLateNoCard | OutboundAction::None => {
                Ok(None)
            }
        }
    })
}

/// Clears `pending_report` and `report_in_flight` inside an existing transaction after the server
/// accepts the report so an accepted report is never resent.
pub fn clear_accepted_report_in_tx(
    tx: &Connection,
    run_id: &str,
    now: &str,
) -> Result<RunMoveState> {
    let mut st = load_state(tx, run_id)?;
    let accepted_was_stopped = st
        .pending_report
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|v| v.get("result").and_then(|r| r.as_str()).map(str::to_owned))
        .is_some_and(|r| r == "stopped");
    st.pending_report = None;
    st.report_in_flight = false;
    st.report_had_uncertain_send = false;
    if accepted_was_stopped {
        st.late_no_stop_pressed = false;
        st.late_no_hold = false;
    }
    // S2: when the accepted report was NOT a `stopped` report, NEVER clear `late_no_hold`
    // while the person's late-no card is still open!
    save_state(tx, &st, now)?;
    Ok(st)
}

/// Clears `pending_report` and `report_in_flight` after the server accepts the report so an
/// accepted report is never resent. When `late_no_stop_pressed` was set while an EARLIER
/// non-`stopped` report was in flight, `late_no_stop_pressed` is KEPT so the app immediately sends
/// `stopped` for the block that is open after that answer; it is only cleared once a `stopped`
/// report itself has been accepted.
pub fn clear_accepted_report(
    conn: &mut Connection,
    run_id: &str,
    now: &str,
) -> Result<RunMoveState> {
    with_immediate_tx(conn, run_id, |tx| {
        clear_accepted_report_in_tx(tx, run_id, now)
    })
}

/// Ensures that when `late_no_stop_pressed` is set and `pending_report` is empty inside an
/// existing transaction, a durable `stopped` report with `"state": {}` is built and persisted for
/// the open block.
#[allow(clippy::too_many_arguments)]
pub fn ensure_stopped_report_for_open_block_in_tx(
    tx: &Connection,
    run_id: &str,
    computer: &str,
    flow: &str,
    version: &str,
    block_id: &str,
    block_number: u64,
    now: &str,
) -> Result<Option<String>> {
    let mut st = load_state(tx, run_id)?;
    if !st.late_no_stop_pressed || st.stopped_by_person {
        return Ok(None);
    }
    if let Some(existing) = st.pending_report.clone() {
        return Ok(Some(existing));
    }
    let stopped_report = serde_json::json!({
        "computer": computer,
        "run_id": run_id,
        "flow": flow,
        "version": version,
        "block": block_id,
        "number": block_number,
        "result": "stopped",
        "state": {},
    })
    .to_string();
    st.pending_report = Some(stopped_report.clone());
    st.report_in_flight = false;
    save_state(tx, &st, now)?;
    Ok(Some(stopped_report))
}

/// Ensures that when `late_no_stop_pressed` is set and `pending_report` is empty (for example
/// right after an earlier in-flight report was accepted and the server opened the next block),
/// a durable `stopped` report with `"state": {}` is built and persisted for the open block so
/// `SendStoppedReport` always has a valid payload to send.
#[allow(clippy::too_many_arguments)]
pub fn ensure_stopped_report_for_open_block(
    conn: &mut Connection,
    run_id: &str,
    computer: &str,
    flow: &str,
    version: &str,
    block_id: &str,
    block_number: u64,
    now: &str,
) -> Result<Option<String>> {
    with_immediate_tx(conn, run_id, |tx| {
        ensure_stopped_report_for_open_block_in_tx(
            tx,
            run_id,
            computer,
            flow,
            version,
            block_id,
            block_number,
            now,
        )
    })
}

/// Decides the next outbound server action from durable state (including after a restart).
/// This is the SINGLE decision function shared by `one_move`, `restart_recovery`, and `runner`.
pub fn next_outbound_action(st: &RunMoveState) -> OutboundAction {
    if st.stopped_by_person {
        return OutboundAction::SendEnd;
    }
    if st.late_no_stop_pressed {
        return OutboundAction::SendStoppedReport;
    }
    if st.late_no_hold {
        return OutboundAction::HoldForLateNoCard;
    }
    if let Some(report) = &st.pending_report {
        return OutboundAction::SendSavedReport(report.clone());
    }
    OutboundAction::None
}

/// Sorts a batch of concurrent events into the fixed seven-event priority order.
pub fn sort_by_priority<T>(events: &mut [(EventPriority, T)]) {
    events.sort_by_key(|(prio, _)| *prio);
}
