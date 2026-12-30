//! Guarantee 9 (`who-checks`): author-history tracking per work item, enforcement of the
//! "Who may check" setting, durable outside-change attribution, check-version & evidence binding,
//! and independent tracking of multiple checks on one work item.
//!
//! Rules enforced here:
//! - Any AI conversation/model/provider of the run that wrote an earlier version of a work item
//!   STAYS an author of that item for the whole run.
//! - Every AI checker must run in a fresh start (`is_fresh_start == true`) and may never reuse an
//!   author conversation.
//! - Files changed from outside the run are durably recorded in `blocks_v1_outside_changes` so
//!   cards and reports name them; they may be checked by any AI in a fresh start (except
//!   `PersonOnly`).
//! - A check requires readable evidence (`diff_available == true` and non-empty digests) and an
//!   eligible checker before it may pass; if files changed while it ran, its result is voided.
//! - A failed check (`not_good`) is never erased or downgraded if the same check is later
//!   disallowed or left out, and any non-passing check opens a durable `OpenPointKind::Check`.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::error::{Result, WorkflowError};

use super::one_move::global_run_locks;
use super::safety;

/// Ensures `blocks_v1_work_authors`, `blocks_v1_outside_changes`, and `blocks_v1_check_results`
/// tables exist.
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
        CREATE TABLE IF NOT EXISTS blocks_v1_outside_changes (
            run_id TEXT NOT NULL,
            item_key TEXT NOT NULL,
            version INTEGER NOT NULL,
            paths_summary TEXT NOT NULL,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, item_key, version)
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
    global_run_locks().with_lock(run_id, || -> Result<()> {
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

/// Durably records that `(run_id, item_key, version)` was changed from outside the run, with a
/// scrubbed summary of the externally changed paths for cards and reports.
pub fn record_outside_change(
    conn: &mut Connection,
    run_id: &str,
    item_key: &str,
    version: u32,
    paths_summary: &str,
    private_values: &[String],
    now: &str,
) -> Result<()> {
    let cleaned = safety::scan_and_clean(paths_summary, private_values)
        .map_err(|e| WorkflowError::invalid(e.reason))?
        .text;
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO blocks_v1_outside_changes (
                run_id, item_key, version, paths_summary, recorded_at
            ) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run_id, item_key, i64::from(version), cleaned, now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Durably records an outside-changed file entry even when its content (or its filename itself)
/// cannot be shown due to private values:
/// - Never drops the outside-change attribution.
/// - If `path_name` itself contains a private value or cannot be cleaned, records
///   `"a file was changed from outside (name hidden)"` (plus `"; content hidden"` if applicable).
/// - If `path_name` is clean and `content_hidden == true`, names the path and explicitly states
///   `"changed from outside; content hidden"`.
#[allow(clippy::too_many_arguments)]
pub fn record_outside_change_entry(
    conn: &mut Connection,
    run_id: &str,
    item_key: &str,
    version: u32,
    path_name: &str,
    content_hidden: bool,
    private_values: &[String],
    now: &str,
) -> Result<String> {
    let summary = match safety::scan_and_clean(path_name, private_values) {
        Ok(cleaned) if cleaned.redacted_count == 0 && !cleaned.text.trim().is_empty() => {
            if content_hidden {
                format!("{} (changed from outside; content hidden)", cleaned.text)
            } else {
                format!("{} (changed from outside)", cleaned.text)
            }
        }
        _ => {
            if content_hidden {
                "a file was changed from outside (name hidden; content hidden)".to_owned()
            } else {
                "a file was changed from outside (name hidden)".to_owned()
            }
        }
    };
    record_outside_change(conn, run_id, item_key, version, &summary, &[], now)?;
    Ok(summary)
}

/// Returns the durable outside-change summary for `(run_id, item_key, version)`, if any.
pub fn outside_change_summary(
    conn: &Connection,
    run_id: &str,
    item_key: &str,
    version: u32,
) -> Result<Option<String>> {
    let summary: Option<String> = conn
        .query_row(
            "SELECT paths_summary FROM blocks_v1_outside_changes
             WHERE run_id = ?1 AND item_key = ?2 AND version = ?3",
            params![run_id, item_key, i64::from(version)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(summary)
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

/// Eligibility of `candidate` to check `(run_id, item_key, version)` under `policy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckerEligibility {
    Allowed,
    Refused { reason: &'static str },
}

/// Evaluates whether `candidate` may check `(run_id, item_key, version)` under `policy`.
///
/// - Every AI checker must run in a fresh start (`candidate.is_fresh_start == true`).
/// - If `(run_id, item_key, version)` has a durable outside-change record in
///   `blocks_v1_outside_changes`: any AI in a fresh start is allowed (except `PersonOnly`).
/// - Otherwise, EVERY prior author of ANY version of `(run_id, item_key)` is checked against
///   `policy` (an AI that wrote an earlier version stays an author, and an author conversation is
///   never allowed even under `AnyFreshStart`).
pub fn evaluate_checker(
    conn: &Connection,
    run_id: &str,
    item_key: &str,
    version: u32,
    policy: WhoMayCheck,
    candidate: &CheckerIdentity,
) -> Result<CheckerEligibility> {
    if policy == WhoMayCheck::PersonOnly {
        return Ok(CheckerEligibility::Refused {
            reason: "setting requires the person to check",
        });
    }
    if !candidate.is_fresh_start {
        return Ok(CheckerEligibility::Refused {
            reason: "checker must run in a fresh start",
        });
    }
    let authors = list_authors(conn, run_id, item_key)?;
    if authors
        .iter()
        .any(|a| a.conversation_id == candidate.conversation_id)
    {
        return Ok(CheckerEligibility::Refused {
            reason: "author conversation cannot check its own work",
        });
    }
    if outside_change_summary(conn, run_id, item_key, version)?.is_some() {
        return Ok(CheckerEligibility::Allowed);
    }
    match policy {
        WhoMayCheck::AnyFreshStart | WhoMayCheck::OtherConversation => {}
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
    /// Evidence (diff or digests) was missing or unreadable: check cannot pass.
    VoidedMissingEvidence,
    /// Checker was not eligible under `WhoMayCheck` policy: check cannot pass.
    RefusedIneligibleChecker {
        reason: &'static str,
    },
}

/// Records a check's result against `(started_version, started_digest)` vs `(live_version, live_digest)`
/// under the per-run lock and an `IMMEDIATE` transaction.
///
/// - Requires `diff_available == true` and non-empty digests before a check can pass.
/// - Re-checks `evaluate_checker` inside the transaction before recording `passed`.
/// - Preserves an existing `not_good` verdict on the same version if a later attempt is
///   `not_allowed` or `left_out` (a failed check stays failed even if later disallowed).
/// - Synchronizes a durable `OpenPointKind::Check` in `blocks_v1_open_points`: opens it on any
///   non-passing status and settles it for `started_version` only when `passed`.
#[allow(clippy::too_many_arguments)]
pub fn record_check_result(
    conn: &mut Connection,
    run_id: &str,
    item_key: &str,
    check_step_id: &str,
    policy: WhoMayCheck,
    checker: Option<&CheckerIdentity>,
    diff_available: bool,
    started_version: u32,
    started_digest: &str,
    live_version: u32,
    live_digest: &str,
    verdict: &str,
    good_word: &str,
    now: &str,
) -> Result<CheckOutcome> {
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let wants_pass = verdict == good_word;
        if wants_pass {
            if !diff_available || started_digest.trim().is_empty() || live_digest.trim().is_empty()
            {
                return Ok(CheckOutcome::VoidedMissingEvidence);
            }
            if live_version != started_version || live_digest != started_digest {
                return Ok(CheckOutcome::VoidedContentChanged);
            }
            let Some(cand) = checker else {
                return Ok(CheckOutcome::RefusedIneligibleChecker {
                    reason: "missing checker identity",
                });
            };
            if let CheckerEligibility::Refused { reason } =
                evaluate_checker(&tx, run_id, item_key, started_version, policy, cand)?
            {
                return Ok(CheckOutcome::RefusedIneligibleChecker { reason });
            }
        } else if live_version != started_version
            || (!started_digest.trim().is_empty()
                && !live_digest.trim().is_empty()
                && live_digest != started_digest)
        {
            return Ok(CheckOutcome::VoidedContentChanged);
        }

        let (mut status, mut outcome) = if wants_pass {
            ("passed", CheckOutcome::RecordedPassed)
        } else if verdict == "not_allowed" || verdict == "left_out" {
            ("not_done", CheckOutcome::RecordedLeftOutOrNotAllowed)
        } else {
            ("not_good", CheckOutcome::RecordedNotGood)
        };

        // Preserve a previous failed (`not_good`) verdict on the same version when a later try is
        // `not_allowed` or `left_out`: a failed check stays failed even if later disallowed.
        let existing: Option<(i64, String)> = tx
            .query_row(
                "SELECT checked_version, status FROM blocks_v1_check_results
                 WHERE run_id = ?1 AND item_key = ?2 AND check_step_id = ?3",
                params![run_id, item_key, check_step_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((prev_ver, prev_status)) = existing {
            if i64::from(started_version) < prev_ver {
                return Ok(CheckOutcome::VoidedContentChanged);
            }
            if prev_ver == i64::from(started_version)
                && prev_status == "not_good"
                && status == "not_done"
            {
                status = "not_good";
                outcome = CheckOutcome::RecordedNotGood;
            }
        }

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
                checker.map(|c| c.conversation_id.as_str()),
                now,
            ],
        )?;

        let point_id = format!("check:{item_key}:{check_step_id}");
        if status == "passed" {
            tx.execute(
                "UPDATE blocks_v1_open_points
                 SET subject_version = ?3, settled_for_version = ?3
                 WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
                params![run_id, point_id, i64::from(started_version)],
            )?;
        } else {
            let reason = if status == "not_good" {
                format!("check `{check_step_id}` did not pass on `{item_key}`")
            } else {
                format!("check `{check_step_id}` was not done on `{item_key}`")
            };
            tx.execute(
                "INSERT OR REPLACE INTO blocks_v1_open_points (
                    run_id, point_id, kind, reason, subject_key, subject_version,
                    settled_for_version, settled_for_good, showable, created_at
                ) VALUES (?1, ?2, 'check', ?3, ?4, ?5, NULL, 0, 1, ?6)",
                params![
                    run_id,
                    point_id,
                    reason,
                    item_key,
                    i64::from(started_version),
                    now,
                ],
            )?;
        }

        tx.commit()?;
        Ok(outcome)
    })
}

/// Returns `true` ONLY when EVERY required check for `(run_id, item_key)` passed on `current_version`,
/// read in a single consistent SQLite query snapshot.
pub fn all_checks_passed_for_version(
    conn: &Connection,
    run_id: &str,
    item_key: &str,
    required_check_steps: &[&str],
    current_version: u32,
) -> Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT check_step_id FROM blocks_v1_check_results
         WHERE run_id = ?1 AND item_key = ?2
           AND checked_version = ?3 AND status = 'passed'",
    )?;
    let passed_steps: HashSet<String> = stmt
        .query_map(params![run_id, item_key, i64::from(current_version)], |r| {
            r.get(0)
        })?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(required_check_steps
        .iter()
        .all(|step| passed_steps.contains(*step)))
}
