//! Guarantee 8 (`taken-back`): handling permission, account, or automation-level withdrawals
//! while an AI step or the Orchestrator is running.
//!
//! Rules enforced here:
//! - Permission/account/level taken back while an AI runs: stop the AI immediately, end the step
//!   with `not_allowed` (NO card, NO try used, NOTHING added to the person's noes list).
//! - Race between AI result and withdrawal: ordered under the per-run lock. If the withdrawal was
//!   saved first, the later result does NOT count; what the AI had already saved stays and is
//!   named. If the result was saved first, the result counts.
//! - Every withdrawal and result acceptance validates `start_id` against `blocks_v1_ai_starts`
//!   so a call under the wrong run, step, or role fails closed.
//! - Repeated withdrawals for the same `start_id` are idempotent and never overwrite the saved-work
//!   summary or reopen a settled open point.
//! - A check stopped by withdrawal was NOT done (leaves the check open).
//! - If taken back while the Orchestrator is thinking: stop it at once, use no try, and take its
//!   `handover` so the person answers (its question has no `not_allowed`).

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::error::{Result, WorkflowError};

use super::approvals::OpenPointKind;
use super::one_move::global_run_locks;
use super::open_points::{self, OpenPoint};
use super::safety;

/// Ensures `blocks_v1_withdrawals` table exists.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_withdrawals (
            run_id TEXT NOT NULL,
            start_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            outcome TEXT NOT NULL,
            saved_artifacts_summary TEXT,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, start_id)
        );",
    )?;
    Ok(())
}

/// What was taken back while the AI or Orchestrator was running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WithdrawalKind {
    Permission,
    Account,
    Level,
}

impl WithdrawalKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Account => "account",
            Self::Level => "level",
        }
    }
}

/// Result of handling a withdrawal or an AI result competing for the same `start_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakenBackOutcome {
    /// Step AI was stopped before its result was taken up: ends with `not_allowed`, no card,
    /// no try used, no entry in the noes list, and an unseen `NotDone` open point recorded.
    StepNotAllowed {
        uses_try: bool,
        adds_to_noes: bool,
        saved_artifacts_summary: Option<String>,
    },
    /// Orchestrator was stopped before answering: takes its `handover` so the person answers.
    OrchestratorHandover { uses_try: bool },
    /// The AI result was already accepted before the withdrawal arrived, so the result stands.
    ResultAlreadyAccepted,
    /// A withdrawal was already recorded for this `start_id`, so the late AI result is ignored.
    LateResultIgnored {
        saved_artifacts_summary: Option<String>,
    },
    /// The AI result won the race and was recorded as accepted.
    ResultAccepted,
}

/// Validates that `start_id` exists in `blocks_v1_ai_starts` and matches `run_id`, and optionally
/// `step_id` and `is_orchestrator`.
fn verify_ai_start_owner(
    conn: &Connection,
    run_id: &str,
    start_id: &str,
    expected_step_and_role: Option<(&str, bool)>,
) -> Result<()> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT run_id, step_id, is_orchestrator FROM blocks_v1_ai_starts WHERE start_id = ?1",
            params![start_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((owner_run, owner_step, owner_is_orc)) = row else {
        return Err(WorkflowError::InvalidInput(format!(
            "unknown AI start `{start_id}`"
        )));
    };
    if owner_run != run_id {
        return Err(WorkflowError::InvalidInput(format!(
            "AI start `{start_id}` belongs to run `{owner_run}`, not `{run_id}`"
        )));
    }
    if let Some((step_id, is_orchestrator)) = expected_step_and_role {
        if owner_step != step_id || (owner_is_orc != 0) != is_orchestrator {
            return Err(WorkflowError::InvalidInput(format!(
                "AI start `{start_id}` does not match step `{step_id}` / role"
            )));
        }
    }
    Ok(())
}

/// Records a withdrawal arriving while `start_id` is running under the per-run lock.
///
/// Validates `start_id` ownership in `blocks_v1_ai_starts`. If a result for `start_id` was already
/// accepted, returns [`TakenBackOutcome::ResultAlreadyAccepted`]. If a withdrawal was already
/// recorded for `start_id`, returns the previously recorded outcome idempotently without
/// overwriting saved-work summaries or recreating settled open points.
#[allow(clippy::too_many_arguments)]
pub fn record_withdrawal_during_run(
    conn: &mut Connection,
    run_id: &str,
    start_id: &str,
    step_id: &str,
    is_orchestrator: bool,
    is_check: bool,
    kind: WithdrawalKind,
    saved_artifacts_summary: Option<&str>,
    private_values: &[String],
    now: &str,
) -> Result<TakenBackOutcome> {
    let cleaned_saved = match saved_artifacts_summary {
        Some(raw) => Some(
            safety::scan_and_clean(raw, private_values)
                .map_err(|e| WorkflowError::InvalidInput(e.reason))?
                .text,
        ),
        None => None,
    };

    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_ai_start_owner(&tx, run_id, start_id, Some((step_id, is_orchestrator)))?;

        let existing: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT outcome, saved_artifacts_summary
                 FROM blocks_v1_withdrawals WHERE run_id = ?1 AND start_id = ?2",
                params![run_id, start_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((outcome, prev_saved)) = existing {
            return match outcome.as_str() {
                "result_accepted" => Ok(TakenBackOutcome::ResultAlreadyAccepted),
                "orchestrator_handover" => {
                    Ok(TakenBackOutcome::OrchestratorHandover { uses_try: false })
                }
                _ => Ok(TakenBackOutcome::StepNotAllowed {
                    uses_try: false,
                    adds_to_noes: false,
                    saved_artifacts_summary: prev_saved,
                }),
            };
        }

        let outcome_tag = if is_orchestrator {
            "orchestrator_handover"
        } else {
            "not_allowed"
        };
        tx.execute(
            "INSERT INTO blocks_v1_withdrawals (
                run_id, start_id, kind, outcome, saved_artifacts_summary, recorded_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                run_id,
                start_id,
                kind.as_str(),
                outcome_tag,
                cleaned_saved.as_deref(),
                now,
            ],
        )?;

        if !is_orchestrator {
            // Record an unseen `NotDone` (or `Check`) open point so the points card names it
            // before the run ends, and what the AI had saved stays and is named.
            let point_kind = if is_check {
                OpenPointKind::Check
            } else {
                OpenPointKind::NotDone
            };
            let reason = match cleaned_saved.as_deref() {
                Some(saved) if !saved.is_empty() => format!(
                    "step `{step_id}` stopped when {} was taken back (saved work kept: {saved})",
                    kind.as_str()
                ),
                _ => format!(
                    "step `{step_id}` stopped when {} was taken back",
                    kind.as_str()
                ),
            };
            let pt = OpenPoint {
                run_id: run_id.to_owned(),
                point_id: format!("taken-back:{start_id}"),
                kind: point_kind,
                reason,
                subject_key: step_id.to_owned(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            };
            tx.execute(
                "INSERT INTO blocks_v1_open_points (
                    run_id, point_id, kind, reason, subject_key, subject_version,
                    settled_for_version, settled_for_good, showable, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 0, 1, ?7)",
                params![
                    pt.run_id,
                    pt.point_id,
                    open_points::kind_as_str(pt.kind),
                    pt.reason,
                    pt.subject_key,
                    i64::from(pt.subject_version),
                    now,
                ],
            )?;
        }

        tx.commit()?;
        if is_orchestrator {
            Ok(TakenBackOutcome::OrchestratorHandover { uses_try: false })
        } else {
            Ok(TakenBackOutcome::StepNotAllowed {
                uses_try: false,
                adds_to_noes: false,
                saved_artifacts_summary: cleaned_saved,
            })
        }
    })
}

/// Attempts to accept an AI result for `start_id` under the per-run lock.
///
/// Validates `start_id` ownership in `blocks_v1_ai_starts`. If a withdrawal was already saved for
/// `start_id`, the result does NOT count and [`TakenBackOutcome::LateResultIgnored`] is returned.
/// Otherwise records `result_accepted` so any later withdrawal cannot invalidate the accepted result.
pub fn try_accept_ai_result(
    conn: &mut Connection,
    run_id: &str,
    start_id: &str,
    now: &str,
) -> Result<TakenBackOutcome> {
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_ai_start_owner(&tx, run_id, start_id, None)?;

        let existing: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT outcome, saved_artifacts_summary
                 FROM blocks_v1_withdrawals WHERE run_id = ?1 AND start_id = ?2",
                params![run_id, start_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((outcome, saved)) = existing {
            if outcome != "result_accepted" {
                return Ok(TakenBackOutcome::LateResultIgnored {
                    saved_artifacts_summary: saved,
                });
            }
            return Ok(TakenBackOutcome::ResultAccepted);
        }
        tx.execute(
            "INSERT INTO blocks_v1_withdrawals (
                run_id, start_id, kind, outcome, saved_artifacts_summary, recorded_at
            ) VALUES (?1, ?2, 'none', 'result_accepted', NULL, ?3)",
            params![run_id, start_id, now],
        )?;
        tx.commit()?;
        Ok(TakenBackOutcome::ResultAccepted)
    })
}
