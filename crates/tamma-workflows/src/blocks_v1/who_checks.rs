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
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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
            checked_by_kind TEXT NOT NULL DEFAULT 'not checked by a second AI',
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, item_key, check_step_id)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_project_who_checks (
            project_id TEXT PRIMARY KEY,
            allow_same_model_fresh INTEGER NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_who_checks_once (
            run_id TEXT NOT NULL,
            step_id TEXT NOT NULL,
            subject_version_key TEXT NOT NULL,
            action TEXT NOT NULL,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (run_id, step_id, subject_version_key)
        );",
    )?;
    // Upgrade older databases that created `blocks_v1_check_results` before `checked_by_kind`.
    let has_checked_by: bool = {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_check_results)")?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        cols.iter().any(|c| c == "checked_by_kind")
    };
    if !has_checked_by {
        conn.execute(
            "ALTER TABLE blocks_v1_check_results
             ADD COLUMN checked_by_kind TEXT NOT NULL DEFAULT 'not checked by a second AI'",
            [],
        )?;
    }
    Ok(())
}

/// One of the three user-visible check-provenance labels (CONTRACT "Who may check" / CC3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckedByKind {
    AnotherModel,
    SameModelFreshStart,
    NotCheckedBySecondAi,
}

impl CheckedByKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AnotherModel => "another model",
            Self::SameModelFreshStart => "the same model, fresh start",
            Self::NotCheckedBySecondAi => "not checked by a second AI",
        }
    }
}

/// Computes a deterministic version/digest key for the texts checked by a check step (CC1).
/// A retry of the same check on the same text versions keeps the same key; a different step,
/// a new round, or a revised text produces a different key.
pub fn compute_subject_version_key(
    conn: &Connection,
    run_id: &str,
    reviewed_steps: &[String],
) -> Result<String> {
    let mut parts: Vec<String> = Vec::new();
    if reviewed_steps.is_empty() {
        for saved in safety::list_all_latest_versions_oldest_first(conn, run_id)? {
            parts.push(format!(
                "{}:v{}:{}",
                saved.step_id, saved.version, saved.sha256
            ));
        }
    } else {
        let mut sorted: Vec<String> = reviewed_steps.to_vec();
        sorted.sort();
        sorted.dedup();
        for step in sorted {
            let bare = step.rsplit('/').next().unwrap_or(step.as_str());
            let found = safety::latest_version(conn, run_id, &step)?
                .or(safety::latest_version(conn, run_id, bare)?);
            if let Some(saved) = found {
                parts.push(format!("{step}:v{}:{}", saved.version, saved.sha256));
            } else {
                parts.push(format!("{step}:v0"));
            }
        }
    }
    Ok(parts.join(";"))
}

/// Records a one-check grant (`use_same_model_fresh` or `i_check_myself`) scoped strictly to
/// `(run_id, step_id, subject_version_key)` inside an active transaction (CC1).
pub fn record_who_checks_once_in_tx(
    tx: &Connection,
    run_id: &str,
    step_id: &str,
    subject_version_key: &str,
    action: &str,
    now: &str,
) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO blocks_v1_who_checks_once (
            run_id, step_id, subject_version_key, action, recorded_at
        ) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![run_id, step_id, subject_version_key, action, now],
    )?;
    Ok(())
}

/// Looks up a scoped one-check grant for exact `(run_id, step_id, subject_version_key)` (CC1).
pub fn lookup_who_checks_once(
    conn: &Connection,
    run_id: &str,
    step_id: &str,
    subject_version_key: &str,
) -> Result<Option<String>> {
    let action: Option<String> = conn
        .query_row(
            "SELECT action FROM blocks_v1_who_checks_once
             WHERE run_id = ?1
               AND step_id = ?2
               AND subject_version_key = ?3
             LIMIT 1",
            params![run_id, step_id, subject_version_key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(action)
}

/// Reads the explicit project-level "Always let the same model check in a fresh start" setting (CC11).
pub fn get_project_allow_same_model_fresh(conn: &Connection, project_id: &str) -> Result<bool> {
    let pid = project_id.trim();
    if pid.is_empty() {
        return Ok(false);
    }
    let val: Option<i64> = conn
        .query_row(
            "SELECT allow_same_model_fresh FROM blocks_v1_project_who_checks WHERE project_id = ?1",
            params![pid],
            |r| r.get(0),
        )
        .optional()?;
    Ok(val.unwrap_or(0) != 0)
}

/// Updates (or revokes when `allow == false`) the explicit project-level "Always let the same
/// model check in a fresh start" setting (CC11).
pub fn set_project_allow_same_model_fresh(
    conn: &Connection,
    project_id: &str,
    allow: bool,
    now: &str,
) -> Result<()> {
    let pid = project_id.trim();
    if pid.is_empty() {
        return Err(WorkflowError::invalid(
            "project_id is required for project who_checks setting",
        ));
    }
    conn.execute(
        "INSERT OR REPLACE INTO blocks_v1_project_who_checks (
            project_id, allow_same_model_fresh, updated_at
        ) VALUES (?1, ?2, ?3)",
        params![pid, i64::from(allow), now],
    )?;
    Ok(())
}

/// Summarizes all recorded checks for `run_id` and derives the overall 3-way provenance label
/// (`"another model"`, `"the same model, fresh start"`, or `"not checked by a second AI"`) (CC3).
pub fn summarize_run_checks(conn: &Connection, run_id: &str) -> Result<(Vec<Value>, &'static str)> {
    let mut stmt = conn.prepare(
        "SELECT item_key, check_step_id, checked_version, status, checked_by_kind, recorded_at
         FROM blocks_v1_check_results
         WHERE run_id = ?1
         ORDER BY recorded_at ASC, check_step_id ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut checks = Vec::with_capacity(rows.len());
    let mut any_passed_another = false;
    let mut any_passed_same = false;
    let mut any_not_second_ai = false;
    for (item_key, check_step_id, checked_version, status, checked_by_kind, recorded_at) in rows {
        let normalized_by = match checked_by_kind.as_str() {
            "another model" => CheckedByKind::AnotherModel.as_str(),
            "the same model, fresh start" => CheckedByKind::SameModelFreshStart.as_str(),
            _ => CheckedByKind::NotCheckedBySecondAi.as_str(),
        };
        if status == "passed" {
            match normalized_by {
                "another model" => any_passed_another = true,
                "the same model, fresh start" => any_passed_same = true,
                _ => any_not_second_ai = true,
            }
        } else {
            any_not_second_ai = true;
        }
        checks.push(json!({
            "item_key": item_key,
            "check_step_id": check_step_id,
            "checked_version": checked_version,
            "status": status,
            "checked_by": normalized_by,
            "recorded_at": recorded_at,
        }));
    }
    let overall = if checks.is_empty() || any_not_second_ai {
        CheckedByKind::NotCheckedBySecondAi.as_str()
    } else if any_passed_same {
        CheckedByKind::SameModelFreshStart.as_str()
    } else if any_passed_another {
        CheckedByKind::AnotherModel.as_str()
    } else {
        CheckedByKind::NotCheckedBySecondAi.as_str()
    };
    Ok((checks, overall))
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorRecord {
    pub conversation_id: String,
    pub model: String,
    pub provider: String,
}

/// Records an AI author for `(run_id, item_key, version)`. Earlier authors are never overwritten:
/// every AI of the run that wrote an earlier version stays an author.
/// Records an author row inside an existing transaction so result text and author provenance
/// commit atomically (CC7).
pub fn record_work_author_in_tx(
    tx: &Connection,
    run_id: &str,
    item_key: &str,
    version: u32,
    author: &AuthorRecord,
    now: &str,
) -> Result<()> {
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
    Ok(())
}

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
        record_work_author_in_tx(&tx, run_id, item_key, version, author, now)?;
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
///
/// Records a check's result inside an existing transaction (CC3).
///
/// Called by both [`record_check_result`] and the production commit paths (`BlockDriver` for AI
/// checks and `service_ipc` for the person's own `"I check it myself"` checks) so check results
/// and open points are committed atomically with the step result.
#[allow(clippy::too_many_arguments)]
pub fn record_check_result_in_tx(
    tx: &Connection,
    run_id: &str,
    item_key: &str,
    check_step_id: &str,
    policy: WhoMayCheck,
    checker: Option<&CheckerIdentity>,
    checked_by_kind: CheckedByKind,
    diff_available: bool,
    started_version: u32,
    started_digest: &str,
    live_version: u32,
    live_digest: &str,
    verdict: &str,
    good_word: &str,
    now: &str,
) -> Result<CheckOutcome> {
    let wants_pass = verdict == good_word;
    let is_person_check = checked_by_kind == CheckedByKind::NotCheckedBySecondAi
        && policy == WhoMayCheck::PersonOnly
        && checker.is_none();
    if wants_pass {
        if !diff_available || started_digest.trim().is_empty() || live_digest.trim().is_empty() {
            return Ok(CheckOutcome::VoidedMissingEvidence);
        }
        if live_version != started_version || live_digest != started_digest {
            return Ok(CheckOutcome::VoidedContentChanged);
        }
        if !is_person_check {
            let Some(cand) = checker else {
                return Ok(CheckOutcome::RefusedIneligibleChecker {
                    reason: "missing checker identity",
                });
            };
            if let CheckerEligibility::Refused { reason } =
                evaluate_checker(tx, run_id, item_key, started_version, policy, cand)?
            {
                return Ok(CheckOutcome::RefusedIneligibleChecker { reason });
            }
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
            checker_conversation_id, checked_by_kind, recorded_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            run_id,
            item_key,
            check_step_id,
            i64::from(started_version),
            status,
            checker.map(|c| c.conversation_id.as_str()),
            checked_by_kind.as_str(),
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

    Ok(outcome)
}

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
    let checked_by_kind = match (policy, checker) {
        (WhoMayCheck::PersonOnly, None) => CheckedByKind::NotCheckedBySecondAi,
        (WhoMayCheck::AnyFreshStart | WhoMayCheck::OtherConversation, Some(_)) => {
            CheckedByKind::SameModelFreshStart
        }
        (WhoMayCheck::OtherModel | WhoMayCheck::OtherProvider, Some(_)) => {
            CheckedByKind::AnotherModel
        }
        _ => CheckedByKind::NotCheckedBySecondAi,
    };
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcome = record_check_result_in_tx(
            &tx,
            run_id,
            item_key,
            check_step_id,
            policy,
            checker,
            checked_by_kind,
            diff_available,
            started_version,
            started_digest,
            live_version,
            live_digest,
            verdict,
            good_word,
            now,
        )?;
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
