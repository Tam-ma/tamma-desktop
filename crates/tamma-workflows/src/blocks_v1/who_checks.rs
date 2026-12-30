//! Guarantee 9 (`who-checks`): author-history tracking per work item, enforcement of the
//! "Who may check" setting, outside-change handling, check-version binding, and independent
//! tracking of multiple checks on one work item.
//!
//! Rules enforced here:
//! - Any AI conversation/model/provider of the run that wrote an earlier version of a work item
//!   STAYS an author of that item for the whole run.
//! - Files changed from outside the run may be checked by any AI in a fresh start, and card and
//!   report name them as externally changed.
//! - A check that was left out or `not_allowed` stays an open point of its own, even if another
//!   check passed on the same work (a level at 100 still cannot accept).
//! - A check judges the exact version/digest it was given when it started; if files changed while
//!   it ran, its result is voided (`CheckOutcome::VoidedContentChanged`).

use rusqlite::{params, Connection, TransactionBehavior};

use crate::error::Result;

use super::one_move::global_run_locks;

/// Ensures `blocks_v1_work_authors` and `blocks_v1_check_results` tables exist.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_work_authors (
            run_id TEXT NOT NULL,
            item_key TEXT NOT NULL,
            version INTEGER NOT NULL,
            conversation_id TEXT NOT NULL,
            model TEXT NOT NULL,
            provider TEXT NOT NULL,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, item_key, version, conversation_id)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_check_results (
            run_id TEXT NOT NULL,
            item_key TEXT NOT NULL,
            check_step_id TEXT NOT NULL,
            checked_version INTEGER NOT NULL,
            status TEXT NOT NULL,
            checker_conversation_id TEXT,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, item_key, check_step_id)
        );",
    )?;
    Ok(())
}

/// The person's "Who may check" setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhoMayCheck {
    AnyFreshStart,
    OtherConversation,
    OtherModel,
    OtherProvider,
    PersonOnly,
}

/// Identity of a candidate AI checker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckerIdentity {
    pub conversation_id: String,
    pub model: String,
    pub provider: String,
    pub is_fresh_start: bool,
}

/// Recorded author of one version of a work item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorRecord {
    pub conversation_id: String,
    pub model: String,
    pub provider: String,
}

/// Records an AI author for `(run_id, item_key, version)`. Earlier authors are never overwritten:
/// every AI of the run that wrote an earlier version stays an author.
pub fn record_work_author(
    conn: &mut Connection,
    run_id: &str,
    item_key: &str,
    version: u32,
    author: &AuthorRecord,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO blocks_v1_work_authors (
                run_id, item_key, version, conversation_id, model, provider, recorded_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run_id,
                item_key,
                i64::from(version),
                author.conversation_id,
                author.model,
                author.provider,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Lists all recorded authors across ALL versions of `(run_id, item_key)`.
pub fn list_authors(conn: &Connection, run_id: &str, item_key: &str) -> Result<Vec<AuthorRecord>> {
    let mut stmt = conn.prepare(
        "SELECT conversation_id, model, provider
         FROM blocks_v1_work_authors
         WHERE run_id = ?1 AND item_key = ?2
         ORDER BY version ASC, conversation_id ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id, item_key], |r| {
            Ok(AuthorRecord {
                conversation_id: r.get(0)?,
                model: r.get(1)?,
                provider: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Eligibility of `candidate` to check `(run_id, item_key)` under `policy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckerEligibility {
    Allowed,
    Refused { reason: &'static str },
}

/// Evaluates whether `candidate` may check `(run_id, item_key)` under `policy`.
///
/// - When `changed_from_outside == true`: any AI in a fresh start is allowed (except `PersonOnly`).
/// - Otherwise, EVERY prior author of ANY version of `(run_id, item_key)` is checked against
///   `policy` (an AI that wrote an earlier version stays an author).
pub fn evaluate_checker(
    conn: &Connection,
    run_id: &str,
    item_key: &str,
    policy: WhoMayCheck,
    candidate: &CheckerIdentity,
    changed_from_outside: bool,
) -> Result<CheckerEligibility> {
    if policy == WhoMayCheck::PersonOnly {
        return Ok(CheckerEligibility::Refused {
            reason: "setting requires the person to check",
        });
    }
    if changed_from_outside {
        return if candidate.is_fresh_start {
            Ok(CheckerEligibility::Allowed)
        } else {
            Ok(CheckerEligibility::Refused {
                reason: "outside changes must be checked in a fresh start",
            })
        };
    }

    let authors = list_authors(conn, run_id, item_key)?;
    match policy {
        WhoMayCheck::AnyFreshStart => {
            if !candidate.is_fresh_start {
                return Ok(CheckerEligibility::Refused {
                    reason: "checker must run in a fresh start",
                });
            }
        }
        WhoMayCheck::OtherConversation => {
            if authors
                .iter()
                .any(|a| a.conversation_id == candidate.conversation_id)
            {
                return Ok(CheckerEligibility::Refused {
                    reason: "author conversation cannot check its own work",
                });
            }
        }
        WhoMayCheck::OtherModel => {
            if authors.iter().any(|a| a.model == candidate.model) {
                return Ok(CheckerEligibility::Refused {
                    reason: "author model cannot check its own work",
                });
            }
        }
        WhoMayCheck::OtherProvider => {
            if authors.iter().any(|a| a.provider == candidate.provider) {
                return Ok(CheckerEligibility::Refused {
                    reason: "author provider cannot check its own work",
                });
            }
        }
        WhoMayCheck::PersonOnly => unreachable!(),
    }
    Ok(CheckerEligibility::Allowed)
}

/// Outcome of recording a check verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    RecordedPassed,
    RecordedNotGood,
    RecordedLeftOutOrNotAllowed,
    /// Work changed while the check was running: result is voided and does NOT count.
    VoidedContentChanged,
}

/// Records a check's result against `(started_version, started_digest)` vs `(live_version, live_digest)`.
///
/// Only passes when `live_version == started_version && live_digest == started_digest` AND
/// `verdict == good_word`. Multiple checks on the same work item are tracked independently by
/// `check_step_id`, so a left-out or `not_allowed` check stays open even if another check passed.
#[allow(clippy::too_many_arguments)]
pub fn record_check_result(
    conn: &mut Connection,
    run_id: &str,
    item_key: &str,
    check_step_id: &str,
    started_version: u32,
    started_digest: &str,
    live_version: u32,
    live_digest: &str,
    verdict: &str,
    good_word: &str,
    checker_conversation_id: Option<&str>,
    now: &str,
) -> Result<CheckOutcome> {
    if live_version != started_version || live_digest != started_digest {
        return Ok(CheckOutcome::VoidedContentChanged);
    }
    let (status, outcome) = if verdict == good_word {
        ("passed", CheckOutcome::RecordedPassed)
    } else if verdict == "not_allowed" || verdict == "left_out" {
        ("not_done", CheckOutcome::RecordedLeftOutOrNotAllowed)
    } else {
        ("not_good", CheckOutcome::RecordedNotGood)
    };
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO blocks_v1_check_results (
                run_id, item_key, check_step_id, checked_version, status,
                checker_conversation_id, recorded_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run_id,
                item_key,
                check_step_id,
                i64::from(started_version),
                status,
                checker_conversation_id,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(outcome)
    })
}

/// Returns `true` ONLY when EVERY required check for `(run_id, item_key)` passed on `current_version`.
/// If two checks exist and one passed while the other was left out or `not_allowed`, returns `false`.
pub fn all_checks_passed_for_version(
    conn: &Connection,
    run_id: &str,
    item_key: &str,
    required_check_steps: &[&str],
    current_version: u32,
) -> Result<bool> {
    for step_id in required_check_steps {
        let passed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocks_v1_check_results
             WHERE run_id = ?1 AND item_key = ?2 AND check_step_id = ?3
               AND checked_version = ?4 AND status = 'passed'",
            params![run_id, item_key, step_id, i64::from(current_version)],
            |r| r.get(0),
        )?;
        if passed == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
