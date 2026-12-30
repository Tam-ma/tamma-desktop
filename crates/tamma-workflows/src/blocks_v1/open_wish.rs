//! Guarantee 10 (`open-wish`): durable tracking of wishes expressed by the person (via card
//! words, withdrawn answers from a late `no`, or a `no` with words while a file changed).
//!
//! Rules enforced here:
//! - Every open wish is scrubbed for private values before persisting and tracked atomically as an
//!   `OpenPointKind::Wish` point.
//! - Words from a withdrawn or refused answer are marked `as_info_only = true` AND their card
//!   point reason is updated in the same transaction: they are NO longer an order; later steps
//!   receive them only with that mark until settled.
//! - When settled with a tick (either via `settle_wish_task` or via `open_points::settle_points`):
//!   what the words ask for is no task any more (`task_settled = true`), while any prohibition
//!   (`forbids`) STILL holds (including for checks!).
//! - Unlike other tick-settled points, a settled wish does NOT reopen on later work.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::error::{Result, WorkflowError};

use super::one_move::global_run_locks;
use super::safety;

/// Ensures `blocks_v1_wishes` table exists.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_wishes (
            run_id TEXT NOT NULL,
            wish_id TEXT NOT NULL,
            words TEXT NOT NULL,
            forbids TEXT,
            as_info_only INTEGER NOT NULL DEFAULT 0,
            task_settled INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            PRIMARY KEY (run_id, wish_id)
        );",
    )?;
    Ok(())
}

/// One durable wish recorded on a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wish {
    pub run_id: String,
    pub wish_id: String,
    pub words: String,
    /// Optional prohibition expressed in the words; still holds even after `task_settled == true`.
    pub forbids: Option<String>,
    /// True when the answer that carried these words was later withdrawn or refused: later steps
    /// get them only as information, never as an order.
    pub as_info_only: bool,
    /// True once settled (e.g. via tick): the requested task is settled, while `forbids` still holds.
    pub task_settled: bool,
}

/// Records an open wish and its corresponding `OpenPointKind::Wish` row inside a caller-owned
/// SQLite transaction, scrubbing `words` and `forbids` for private values first.
#[allow(clippy::too_many_arguments)]
pub fn record_open_wish_in_tx(
    conn: &Connection,
    run_id: &str,
    wish_id: &str,
    words: &str,
    forbids: Option<&str>,
    as_info_only: bool,
    private_values: &[String],
    now: &str,
) -> Result<()> {
    let cleaned_words = safety::scan_and_clean(words, private_values)
        .map_err(|e| WorkflowError::invalid(e.reason))?
        .text;
    let cleaned_forbids = match forbids {
        Some(f) => Some(
            safety::scan_and_clean(f, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?
                .text,
        ),
        None => None,
    };
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_wishes (
            run_id, wish_id, words, forbids, as_info_only, task_settled, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
        params![
            run_id,
            wish_id,
            cleaned_words,
            cleaned_forbids.as_deref(),
            i64::from(as_info_only),
            now
        ],
    )?;
    let reason = if as_info_only {
        format!("withdrawn/refused words (information only): {cleaned_words}")
    } else {
        format!("open wish: {cleaned_words}")
    };
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_open_points (
            run_id, point_id, kind, reason, subject_key, subject_version,
            settled_for_version, settled_for_good, showable, created_at
        ) VALUES (?1, ?2, 'wish', ?3, ?4, 1, NULL, 0, 1, ?5)",
        params![run_id, format!("wish:{wish_id}"), reason, wish_id, now],
    )?;
    Ok(())
}

/// Records an open wish and its corresponding `OpenPointKind::Wish` row atomically under the
/// per-run lock, scrubbing `words` and `forbids` for private values first.
#[allow(clippy::too_many_arguments)]
pub fn record_open_wish(
    conn: &mut Connection,
    run_id: &str,
    wish_id: &str,
    words: &str,
    forbids: Option<&str>,
    as_info_only: bool,
    private_values: &[String],
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_open_wish_in_tx(
            &tx,
            run_id,
            wish_id,
            words,
            forbids,
            as_info_only,
            private_values,
            now,
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Marks a wish as `as_info_only = true` (e.g. after a late no withdraws the answer that carried
/// it) and updates its `blocks_v1_open_points` card reason in the same transaction.
pub fn mark_wish_info_only(conn: &mut Connection, run_id: &str, wish_id: &str) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let words: Option<String> = tx
            .query_row(
                "SELECT words FROM blocks_v1_wishes WHERE run_id = ?1 AND wish_id = ?2",
                params![run_id, wish_id],
                |r| r.get(0),
            )
            .optional()?;
        tx.execute(
            "UPDATE blocks_v1_wishes SET as_info_only = 1 WHERE run_id = ?1 AND wish_id = ?2",
            params![run_id, wish_id],
        )?;
        if let Some(words) = words {
            tx.execute(
                "UPDATE blocks_v1_open_points
                 SET reason = ?3
                 WHERE run_id = ?1 AND point_id = ?2",
                params![
                    run_id,
                    format!("wish:{wish_id}"),
                    format!("withdrawn/refused words (information only): {words}"),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}

/// Settles the task portion of `wish_id` (e.g. via tick). Any `forbids` clause remains active for
/// later steps and checks.
pub fn settle_wish_task(conn: &mut Connection, run_id: &str, wish_id: &str) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE blocks_v1_wishes SET task_settled = 1 WHERE run_id = ?1 AND wish_id = ?2",
            params![run_id, wish_id],
        )?;
        tx.execute(
            "UPDATE blocks_v1_open_points
             SET settled_for_version = subject_version
             WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
            params![run_id, format!("wish:{wish_id}")],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Lists all wishes for `run_id` in chronological order.
pub fn list_wishes(conn: &Connection, run_id: &str) -> Result<Vec<Wish>> {
    let mut stmt = conn.prepare(
        "SELECT run_id, wish_id, words, forbids, as_info_only, task_settled
         FROM blocks_v1_wishes
         WHERE run_id = ?1
         ORDER BY created_at ASC, wish_id ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            Ok(Wish {
                run_id: r.get(0)?,
                wish_id: r.get(1)?,
                words: r.get(2)?,
                forbids: r.get(3)?,
                as_info_only: r.get::<_, i64>(4)? != 0,
                task_settled: r.get::<_, i64>(5)? != 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Formats active wishes and prohibitions for a step or check brief:
/// - Unsettled, non-info-only wishes appear as active tasks.
/// - `as_info_only` wishes appear explicitly marked as information only (not an order).
/// - All `forbids` clauses remain enforced even after `task_settled == true`.
pub fn format_wishes_for_step(wishes: &[Wish]) -> Vec<String> {
    let mut out = Vec::new();
    for w in wishes {
        if !w.task_settled {
            if w.as_info_only {
                out.push(format!("[information only, not an order] {}", w.words));
            } else {
                out.push(format!("[open wish] {}", w.words));
            }
        }
        if let Some(forbids) = w.forbids.as_deref().filter(|s| !s.is_empty()) {
            out.push(format!("[still forbidden] {forbids}"));
        }
    }
    out
}
