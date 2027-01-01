//! Guarantee 5 (`a-no-holds`): durable refusal store for `blocks.v1` runs and checkouts.
//!
//! - A `no` to an action holds for the same thing in this run and in later runs on the checkout.
//! - A `no` to a text keeps levels and the Orchestrator away from it and its next versions until
//!   the person explicitly says yes.
//! - A `no` to an AI start forces asking the person before every start of that kind of work in
//!   this run (clearing only that kind of work if the person chooses "Decide this by my settings
//!   again").
//! - A `no` voids every unused `yes` for the same thing; a `yes` to a start counts for ONE start
//!   and is consumed when the start is written (even if the AI breaks off).

use rusqlite::{params, Connection};

use crate::error::Result;

/// Ensures the `blocks_v1_refusals` and `blocks_v1_single_yes` tables exist.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_refusals (
            scope TEXT NOT NULL,
            scope_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            target TEXT NOT NULL,
            summary TEXT NOT NULL,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (scope, scope_id, kind, target)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_single_yes (
            run_id TEXT NOT NULL,
            target TEXT NOT NULL,
            granted_at TEXT NOT NULL,
            PRIMARY KEY (run_id, target)
        );",
    )?;
    Ok(())
}

/// Records a `no` to an action on `(checkout_id, run_id, target)` and voids any unused `yes` for
/// that target. Holds in this run and in later runs on the same checkout.
pub fn record_no_to_action(
    conn: &Connection,
    checkout_id: &str,
    run_id: &str,
    target: &str,
    summary: &str,
    now: &str,
) -> Result<()> {
    for (scope, scope_id) in [("run", run_id), ("checkout", checkout_id)] {
        conn.execute(
            "INSERT OR REPLACE INTO blocks_v1_refusals (scope, scope_id, kind, target, summary, recorded_at)
             VALUES (?1, ?2, 'action', ?3, ?4, ?5)",
            params![scope, scope_id, target, summary, now],
        )?;
    }
    void_unused_yes(conn, run_id, target)?;
    Ok(())
}

/// Returns `true` if `target` was refused as an action in `run_id` or in an earlier run on
/// `checkout_id`.
pub fn is_action_refused(
    conn: &Connection,
    checkout_id: &str,
    run_id: &str,
    target: &str,
) -> Result<bool> {
    let found: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_refusals
         WHERE kind = 'action' AND target = ?1
           AND ((scope = 'run' AND scope_id = ?2) OR (scope = 'checkout' AND scope_id = ?3))",
        params![target, run_id, checkout_id],
        |r| r.get(0),
    )?;
    Ok(found > 0)
}

/// Records a `no` to a text/work subject in `run_id`: blocks levels and the Orchestrator from
/// accepting this subject (and its subsequent versions) until the person explicitly says yes.
pub fn record_no_to_text(
    conn: &Connection,
    run_id: &str,
    subject_id: &str,
    summary: &str,
    now: &str,
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_refusals (scope, scope_id, kind, target, summary, recorded_at)
         VALUES ('run', ?1, 'text', ?2, ?3, ?4)",
        params![run_id, subject_id, summary, now],
    )?;
    void_unused_yes(conn, run_id, subject_id)?;
    Ok(())
}

/// Clears a text refusal when the person explicitly accepts the subject.
pub fn clear_text_refusal_by_person_yes(
    conn: &Connection,
    run_id: &str,
    subject_id: &str,
) -> Result<()> {
    conn.execute(
        "DELETE FROM blocks_v1_refusals
         WHERE scope = 'run' AND scope_id = ?1 AND kind = 'text' AND target = ?2",
        params![run_id, subject_id],
    )?;
    Ok(())
}

/// Returns `true` if `subject_id` has an active text refusal in `run_id` (blocking level and
/// Orchestrator auto-acceptance across all newer versions until the person says yes).
pub fn is_text_refused(conn: &Connection, run_id: &str, subject_id: &str) -> Result<bool> {
    let found: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_refusals
         WHERE scope = 'run' AND scope_id = ?1 AND kind = 'text' AND target = ?2",
        params![run_id, subject_id],
        |r| r.get(0),
    )?;
    Ok(found > 0)
}

/// Records a `no` to starting an AI of `work_kind` in `run_id`: forces asking the person before
/// every start of `work_kind` in this run, and voids any unused single-start `yes` for it.
pub fn record_no_to_ai_start(
    conn: &Connection,
    run_id: &str,
    work_kind: &str,
    summary: &str,
    now: &str,
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_refusals (scope, scope_id, kind, target, summary, recorded_at)
         VALUES ('run', ?1, 'ai_start', ?2, ?3, ?4)",
        params![run_id, work_kind, summary, now],
    )?;
    void_unused_yes(conn, run_id, work_kind)?;
    Ok(())
}

/// Returns `true` if `work_kind` must ask the person before starting in `run_id`.
pub fn ai_start_requires_person(conn: &Connection, run_id: &str, work_kind: &str) -> Result<bool> {
    let found: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_refusals
         WHERE scope = 'run' AND scope_id = ?1 AND kind = 'ai_start' AND target = ?2",
        params![run_id, work_kind],
        |r| r.get(0),
    )?;
    Ok(found > 0)
}

/// "Decide this by my settings again": clears ONLY the `ai_start` refusal for `work_kind`,
/// leaving every other refusal untouched.
pub fn restore_settings_for_work_kind(
    conn: &Connection,
    run_id: &str,
    work_kind: &str,
) -> Result<()> {
    conn.execute(
        "DELETE FROM blocks_v1_refusals
         WHERE scope = 'run' AND scope_id = ?1 AND kind = 'ai_start' AND target = ?2",
        params![run_id, work_kind],
    )?;
    Ok(())
}

/// Records a single-use `yes` for `target` (e.g. a single AI start). Consumed atomically when the
/// start is written (even if the AI breaks off).
pub fn grant_single_start_yes(
    conn: &Connection,
    run_id: &str,
    target: &str,
    now: &str,
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_single_yes (run_id, target, granted_at)
         VALUES (?1, ?2, ?3)",
        params![run_id, target, now],
    )?;
    Ok(())
}

/// Returns whether a single-use `yes` grant is currently available for `(run_id, target)`
/// without consuming it (Y8).
pub fn has_single_start_yes(conn: &Connection, run_id: &str, target: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks_v1_single_yes WHERE run_id = ?1 AND target = ?2",
        params![run_id, target],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// Atomically consumes a single-use `yes` for `target` in a single `DELETE` statement so two
/// concurrent consumers can never both succeed. Returns `true` iff a grant was deleted.
pub fn consume_single_start_yes(conn: &Connection, run_id: &str, target: &str) -> Result<bool> {
    let deleted = conn.execute(
        "DELETE FROM blocks_v1_single_yes WHERE run_id = ?1 AND target = ?2",
        params![run_id, target],
    )?;
    Ok(deleted > 0)
}

/// Voids any unused single-use `yes` for `(run_id, target)`.
pub fn void_unused_yes(conn: &Connection, run_id: &str, target: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM blocks_v1_single_yes WHERE run_id = ?1 AND target = ?2",
        params![run_id, target],
    )?;
    Ok(())
}

/// Lists all recorded refusal summaries for `run_id` (to prepend to AI briefs under `safety-floor`).
pub fn list_run_refusals(conn: &Connection, run_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT summary FROM blocks_v1_refusals
         WHERE scope = 'run' AND scope_id = ?1
         ORDER BY recorded_at ASC, kind ASC, target ASC",
    )?;
    let rows = stmt
        .query_map([run_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
