//! Guarantee 13 (`step-broke-off` and `what-a-step-gets`): durable step-try accounting,
//! progress-only retry reset across restarts, unusable check-try counting, Orchestrator help
//! limits with scoped person-words reset, `blocked` text handling, and full step-context assembly
//! with no silent truncation except capped program output.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::error::{Result, WorkflowError};

use super::approvals::OpenPointKind;
use super::one_move::global_run_locks;
use super::open_points;
use super::open_wish::{self, Wish};
use super::safety;

/// Ensures `blocks_v1_step_tries` and `blocks_v1_record_notes` tables exist.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_step_tries (
            run_id TEXT NOT NULL,
            step_id TEXT NOT NULL,
            try_count INTEGER NOT NULL DEFAULT 0,
            last_content_digest TEXT,
            orc_help_count INTEGER NOT NULL DEFAULT 0,
            last_orc_help_digest TEXT,
            last_blocked_text TEXT,
            awaiting_missing_document INTEGER NOT NULL DEFAULT 0,
            last_failed_reason TEXT,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (run_id, step_id)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_record_notes (
            run_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            step_id TEXT NOT NULL,
            note TEXT NOT NULL,
            withdrawn_by_late_no INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            PRIMARY KEY (run_id, seq)
        );",
    )?;
    let has_col: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('blocks_v1_step_tries') WHERE name = 'awaiting_missing_document'",
        [],
        |r| r.get(0),
    )?;
    if has_col == 0 {
        conn.execute(
            "ALTER TABLE blocks_v1_step_tries ADD COLUMN awaiting_missing_document INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let has_reason: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('blocks_v1_step_tries') WHERE name = 'last_failed_reason'",
        [],
        |r| r.get(0),
    )?;
    if has_reason == 0 {
        conn.execute(
            "ALTER TABLE blocks_v1_step_tries ADD COLUMN last_failed_reason TEXT",
            [],
        )?;
    }
    Ok(())
}

/// Current durable try & Orchestrator-help state for `(run_id, step_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepTryState {
    pub try_count: u32,
    pub last_content_digest: Option<String>,
    pub orc_help_count: u32,
    pub last_orc_help_digest: Option<String>,
    pub last_blocked_text: Option<String>,
    pub awaiting_missing_document: bool,
    pub last_failed_reason: Option<String>,
}

/// Reads the durable try state for `(run_id, step_id)`.
pub fn get_step_try_state(conn: &Connection, run_id: &str, step_id: &str) -> Result<StepTryState> {
    let row: Option<StepTryState> = conn
        .query_row(
            "SELECT try_count, last_content_digest, orc_help_count, last_orc_help_digest,
                    last_blocked_text, awaiting_missing_document, last_failed_reason
             FROM blocks_v1_step_tries
             WHERE run_id = ?1 AND step_id = ?2",
            params![run_id, step_id],
            |r| {
                let tc: i64 = r.get(0)?;
                let ohc: i64 = r.get(2)?;
                Ok(StepTryState {
                    try_count: u32::try_from(tc).unwrap_or(u32::MAX),
                    last_content_digest: r.get(1)?,
                    orc_help_count: u32::try_from(ohc).unwrap_or(u32::MAX),
                    last_orc_help_digest: r.get(3)?,
                    last_blocked_text: r.get(4)?,
                    awaiting_missing_document: r.get::<_, i64>(5)? != 0,
                    last_failed_reason: r.get(6)?,
                })
            },
        )
        .optional()?;
    Ok(row.unwrap_or(StepTryState {
        try_count: 0,
        last_content_digest: None,
        orc_help_count: 0,
        last_orc_help_digest: None,
        last_blocked_text: None,
        awaiting_missing_document: false,
        last_failed_reason: None,
    }))
}

/// Durably sets or clears `awaiting_missing_document` for `(run_id, step_id)` so the
/// `done_when: document` retry safeguard (`077-failure-back`) survives restarts and is isolated per
/// run.
pub fn set_awaiting_missing_document(
    conn: &mut Connection,
    run_id: &str,
    step_id: &str,
    awaiting: bool,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prev = get_step_try_state(&tx, run_id, step_id)?;
        tx.execute(
            "INSERT INTO blocks_v1_step_tries (
                run_id, step_id, try_count, last_content_digest, orc_help_count,
                last_orc_help_digest, last_blocked_text, awaiting_missing_document, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(run_id, step_id) DO UPDATE SET
                awaiting_missing_document = excluded.awaiting_missing_document,
                updated_at = excluded.updated_at",
            params![
                run_id,
                step_id,
                i64::from(prev.try_count),
                prev.last_content_digest,
                i64::from(prev.orc_help_count),
                prev.last_orc_help_digest,
                prev.last_blocked_text,
                i64::from(awaiting),
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Outcome of recording a step attempt (including unusable check tries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TryAttemptOutcome {
    /// Attempt produced genuinely new content (progress): `try_count` reset to 1.
    ProgressRecorded { try_count: u32 },
    /// Attempt produced no new content (or unusable output): `try_count` incremented.
    NoProgress { try_count: u32, cap_reached: bool },
}

/// Records a step try inside an existing transaction, optionally updating
/// `awaiting_missing_document` and `last_failed_reason` in the same SQL statement.
#[allow(clippy::too_many_arguments)]
pub fn record_step_try_with_reason_in_tx(
    tx: &Connection,
    run_id: &str,
    step_id: &str,
    new_digest: Option<&str>,
    awaiting_missing_doc: Option<bool>,
    failed_reason: Option<&str>,
    max_tries: u32,
    now: &str,
) -> Result<TryAttemptOutcome> {
    let prev = get_step_try_state(tx, run_id, step_id)?;
    let clean_digest = new_digest.map(str::trim).filter(|s| !s.is_empty());
    let is_progress = match (clean_digest, prev.last_content_digest.as_deref()) {
        (Some(nd), Some(pd)) => nd != pd,
        (Some(_), None) => true,
        (None, _) => false,
    };

    let (next_tries, next_digest, outcome) = if is_progress {
        (
            1u32,
            clean_digest.map(str::to_owned),
            TryAttemptOutcome::ProgressRecorded { try_count: 1 },
        )
    } else {
        let next = prev.try_count.saturating_add(1);
        (
            next,
            prev.last_content_digest,
            TryAttemptOutcome::NoProgress {
                try_count: next,
                cap_reached: next >= max_tries,
            },
        )
    };
    let next_awaiting = awaiting_missing_doc.unwrap_or(prev.awaiting_missing_document);
    let next_reason = match failed_reason {
        Some(r) => Some(r.to_owned()),
        None if is_progress => None,
        None => prev.last_failed_reason,
    };

    tx.execute(
        "INSERT INTO blocks_v1_step_tries (
            run_id, step_id, try_count, last_content_digest, orc_help_count,
            last_orc_help_digest, last_blocked_text, awaiting_missing_document,
            last_failed_reason, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
        ON CONFLICT(run_id, step_id) DO UPDATE SET
            try_count = excluded.try_count,
            last_content_digest = excluded.last_content_digest,
            awaiting_missing_document = excluded.awaiting_missing_document,
            last_failed_reason = excluded.last_failed_reason,
            updated_at = excluded.updated_at",
        params![
            run_id,
            step_id,
            i64::from(next_tries),
            next_digest,
            i64::from(prev.orc_help_count),
            prev.last_orc_help_digest,
            prev.last_blocked_text,
            i64::from(next_awaiting),
            next_reason,
            now,
        ],
    )?;
    Ok(outcome)
}

/// Records a step try inside an existing transaction (optionally updating
/// `awaiting_missing_document` in the same SQL statement).
pub fn record_step_try_in_tx(
    tx: &Connection,
    run_id: &str,
    step_id: &str,
    new_digest: Option<&str>,
    awaiting_missing_doc: Option<bool>,
    max_tries: u32,
    now: &str,
) -> Result<TryAttemptOutcome> {
    record_step_try_with_reason_in_tx(
        tx,
        run_id,
        step_id,
        new_digest,
        awaiting_missing_doc,
        None,
        max_tries,
        now,
    )
}

/// Records a step try under the per-run lock (tests 10 & 11):
/// - Only genuinely new content (`new_digest` non-empty and different from `last_content_digest`)
///   counts as progress and resets `try_count` to 1.
/// - Identical content, empty output, or unusable check output increments `try_count` (surviving
///   restarts) and sets `cap_reached = true` once `try_count >= max_tries`.
pub fn record_step_try(
    conn: &mut Connection,
    run_id: &str,
    step_id: &str,
    new_digest: Option<&str>,
    max_tries: u32,
    now: &str,
) -> Result<TryAttemptOutcome> {
    global_run_locks().with_lock(run_id, || -> Result<TryAttemptOutcome> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcome =
            record_step_try_in_tx(&tx, run_id, step_id, new_digest, None, max_tries, now)?;
        tx.commit()?;
        Ok(outcome)
    })
}

/// Resets `try_count` to 0 for `(run_id, step_id)` inside an existing transaction (CONTRACT line
/// 184: "Try again" and "Give a direction" start the count of failures again).
pub fn reset_step_tries_in_tx(
    tx: &Connection,
    run_id: &str,
    step_id: &str,
    now: &str,
) -> Result<()> {
    let prev = get_step_try_state(tx, run_id, step_id)?;
    tx.execute(
        "INSERT INTO blocks_v1_step_tries (
            run_id, step_id, try_count, last_content_digest, orc_help_count,
            last_orc_help_digest, last_blocked_text, awaiting_missing_document,
            last_failed_reason, updated_at
        ) VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?7, NULL, ?8)
        ON CONFLICT(run_id, step_id) DO UPDATE SET
            try_count = 0,
            last_failed_reason = NULL,
            updated_at = excluded.updated_at",
        params![
            run_id,
            step_id,
            prev.last_content_digest,
            i64::from(prev.orc_help_count),
            prev.last_orc_help_digest,
            prev.last_blocked_text,
            i64::from(prev.awaiting_missing_document),
            now,
        ],
    )?;
    Ok(())
}

/// Checks whether the Orchestrator may help on `(run_id, step_id)` again and, if allowed,
/// records the help attempt under the per-run lock (tests 22 & 25):
/// - Allowed on first help (`orc_help_count == 0`).
/// - Allowed again ONLY when `orc_help_count < max_orc_helps` AND the previous help brought
///   progress (`current_digest` is non-empty and differs from `last_orc_help_digest`).
pub fn try_use_orchestrator_help(
    conn: &mut Connection,
    run_id: &str,
    step_id: &str,
    current_digest: Option<&str>,
    max_orc_helps: u32,
    now: &str,
) -> Result<bool> {
    global_run_locks().with_lock(run_id, || -> Result<bool> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prev = get_step_try_state(&tx, run_id, step_id)?;
        if prev.orc_help_count >= max_orc_helps {
            return Ok(false);
        }
        let clean_cur = current_digest.map(str::trim).filter(|s| !s.is_empty());
        if prev.orc_help_count > 0 {
            let made_progress = match (clean_cur, prev.last_orc_help_digest.as_deref()) {
                (Some(c), Some(p)) => c != p,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if !made_progress {
                return Ok(false);
            }
        }
        let next_count = prev.orc_help_count.saturating_add(1);
        tx.execute(
            "INSERT INTO blocks_v1_step_tries (
                run_id, step_id, try_count, last_content_digest, orc_help_count,
                last_orc_help_digest, last_blocked_text, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(run_id, step_id) DO UPDATE SET
                orc_help_count = excluded.orc_help_count,
                last_orc_help_digest = excluded.last_orc_help_digest,
                updated_at = excluded.updated_at",
            params![
                run_id,
                step_id,
                i64::from(prev.try_count),
                prev.last_content_digest,
                i64::from(next_count),
                clean_cur,
                prev.last_blocked_text,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(true)
    })
}

/// Resets `orc_help_count` (and `last_orc_help_digest`) for `first_step_id` ONLY, called when
/// the person answers a flow question with non-empty words (tests 22 & 25).
pub fn reset_orc_help_for_first_step(
    conn: &mut Connection,
    run_id: &str,
    first_step_id: &str,
    now: &str,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE blocks_v1_step_tries
             SET orc_help_count = 0, last_orc_help_digest = NULL, updated_at = ?3
             WHERE run_id = ?1 AND step_id = ?2",
            params![run_id, first_step_id, now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Records a `blocked` answer text inside an existing transaction.
pub fn record_blocked_text_in_tx(
    tx: &Connection,
    run_id: &str,
    step_id: &str,
    raw_blocked_text: &str,
    private_values: &[String],
    now: &str,
) -> Result<String> {
    let cleaned = safety::scan_and_clean(raw_blocked_text, private_values)
        .map_err(|e| WorkflowError::invalid(e.reason))?
        .text;
    let prev = get_step_try_state(tx, run_id, step_id)?;
    tx.execute(
        "INSERT INTO blocks_v1_step_tries (
            run_id, step_id, try_count, last_content_digest, orc_help_count,
            last_orc_help_digest, last_blocked_text, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ON CONFLICT(run_id, step_id) DO UPDATE SET
            last_blocked_text = excluded.last_blocked_text,
            updated_at = excluded.updated_at",
        params![
            run_id,
            step_id,
            i64::from(prev.try_count),
            prev.last_content_digest,
            i64::from(prev.orc_help_count),
            prev.last_orc_help_digest,
            cleaned,
            now,
        ],
    )?;
    Ok(cleaned)
}

/// Records a `blocked` answer text for `(run_id, step_id)` after scrubbing private values
/// (test 21). It is shown on the card that follows and handed to the next try of the step along
/// with what the person wrote; it is NEVER saved as a step result and NEVER accepted.
pub fn record_blocked_text(
    conn: &mut Connection,
    run_id: &str,
    step_id: &str,
    raw_blocked_text: &str,
    private_values: &[String],
    now: &str,
) -> Result<String> {
    global_run_locks().with_lock(run_id, || -> Result<String> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cleaned =
            record_blocked_text_in_tx(&tx, run_id, step_id, raw_blocked_text, private_values, now)?;
        tx.commit()?;
        Ok(cleaned)
    })
}

/// Appends one `record` step note inside an existing transaction (used by `BlockDriver` to save
/// the note atomically together with the next step cursor).
pub fn append_record_note_in_tx(
    tx: &Connection,
    run_id: &str,
    step_id: &str,
    raw_note: &str,
    private_values: &[String],
    now: &str,
) -> Result<i64> {
    let cleaned = safety::scan_and_clean(raw_note, private_values)
        .map_err(|e| WorkflowError::invalid(e.reason))?
        .text;
    let next_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM blocks_v1_record_notes WHERE run_id = ?1",
        params![run_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO blocks_v1_record_notes (
            run_id, seq, step_id, note, withdrawn_by_late_no, created_at
        ) VALUES (?1, ?2, ?3, ?4, 0, ?5)",
        params![run_id, next_seq, step_id, cleaned, now],
    )?;
    Ok(next_seq)
}

/// Appends one `record` step note in chronological order (oldest first when read back).
pub fn append_record_note(
    conn: &mut Connection,
    run_id: &str,
    step_id: &str,
    raw_note: &str,
    private_values: &[String],
    now: &str,
) -> Result<i64> {
    global_run_locks().with_lock(run_id, || -> Result<i64> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next_seq =
            append_record_note_in_tx(&tx, run_id, step_id, raw_note, private_values, now)?;
        tx.commit()?;
        Ok(next_seq)
    })
}

/// Marks a `record` note as withdrawn by a late `no` (kept in history with an explicit mark).
pub fn mark_record_note_withdrawn(conn: &mut Connection, run_id: &str, seq: i64) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE blocks_v1_record_notes SET withdrawn_by_late_no = 1
             WHERE run_id = ?1 AND seq = ?2",
            params![run_id, seq],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Lists ALL `record` notes for `run_id`, oldest first (`ORDER BY seq ASC`).
pub fn list_record_notes_oldest_first(
    conn: &Connection,
    run_id: &str,
) -> Result<Vec<(i64, String, String, bool)>> {
    let mut stmt = conn.prepare(
        "SELECT seq, step_id, note, withdrawn_by_late_no
         FROM blocks_v1_record_notes
         WHERE run_id = ?1
         ORDER BY seq ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Inputs for assembling a step's full brief (`what-a-step-gets`).
#[derive(Debug, Clone)]
pub struct StepBriefInputs<'a> {
    pub run_id: &'a str,
    pub step_id: &'a str,
    pub reads_steps: &'a [&'a str],
    pub step_texts: &'a [(String, String)],
    pub person_words: &'a [String],
    pub project_areas_summary: Option<&'a str>,
    pub program_output: Option<&'a str>,
    pub max_program_output_bytes: usize,
    pub max_total_brief_bytes: usize,
    pub private_values: &'a [String],
}

/// Outcome of assembling a step's brief.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssembledBrief {
    Ready {
        text: String,
    },
    /// Non-program-output parts exceeded `max_total_brief_bytes`: never silently truncated.
    TooLongForAi {
        total_bytes: usize,
        max_bytes: usize,
    },
}

/// Additional CONTRACT "What a step gets" context supplied by `BlockDriver`.
#[derive(Debug, Clone, Default)]
pub struct ExtraBriefInputs<'a> {
    pub stage_brief: Option<&'a str>,
    pub role: Option<&'a str>,
    pub uses_skills: &'a [String],
    pub done_when: Option<&'a str>,
    pub acceptance_checks: &'a [String],
    pub request_text: Option<&'a str>,
    pub own_last_result: Option<&'a str>,
    pub is_check: bool,
    pub changed_files_summary: Option<&'a str>,
    pub may_read_project: bool,
    /// Allowed result option words declared by the stage (`stage["options"]`, W1c).
    pub stage_options: &'a [String],
    /// Subset of `stage_options` that represent a partial result (`stage["partly"]`, W1c/W3).
    pub partly_options: &'a [String],
    /// State field declarations and current values requested via `reads_state` (Test D).
    pub state_entries: &'a [(String, serde_json::Value, serde_json::Value)],
}

/// Assembles a step's full context (`what-a-step-gets`, CONTRACT lines 294–310) including stage
/// metadata (`brief`, `role`, `uses`, `done_when`, `acceptance_checks`), the run's request, work
/// before it (`reads` or all prior task/look results + `record` notes), its own last result,
/// every open point with its reason, failed/blocked try reasons, person's words newest-first,
/// changed files (for checks), and project areas.
pub fn assemble_full_step_brief(
    conn: &Connection,
    inputs: &StepBriefInputs<'_>,
    extra: &ExtraBriefInputs<'_>,
) -> Result<AssembledBrief> {
    let mut parts: Vec<String> = Vec::new();
    let clean = |raw: &str| -> Result<String> {
        Ok(safety::scan_and_clean(raw, inputs.private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text)
    };

    if let Some(role) = extra.role.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("[role] {}", clean(role)?));
    }
    if !extra.uses_skills.is_empty() {
        let cleaned_skills: Vec<String> = extra
            .uses_skills
            .iter()
            .map(|s| clean(s))
            .collect::<Result<_>>()?;
        parts.push(format!("[skills] {}", cleaned_skills.join(", ")));
    }
    if let Some(dw) = extra.done_when.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("[done_when] {}", clean(dw)?));
    }
    if !extra.acceptance_checks.is_empty() {
        let cleaned_checks: Vec<String> = extra
            .acceptance_checks
            .iter()
            .map(|s| clean(s))
            .collect::<Result<_>>()?;
        parts.push(format!(
            "[acceptance_checks]\n- {}",
            cleaned_checks.join("\n- ")
        ));
    }
    if let Some(sb) = extra.stage_brief.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("[brief]\n{}", clean(sb)?));
    }

    // 1. The request the run began with.
    if let Some(req) = extra.request_text.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("[request]\n{}", clean(req)?));
    }

    // 2. Every `record` note of this run, oldest first.
    let notes = list_record_notes_oldest_first(conn, inputs.run_id)?;
    for (_seq, step_id, note, withdrawn) in notes {
        let cleaned_note = clean(&note)?;
        if withdrawn {
            parts.push(format!(
                "[record {step_id} — withdrawn by late no] {cleaned_note}"
            ));
        } else {
            parts.push(format!("[record {step_id}] {cleaned_note}"));
        }
    }

    // 2b. Requested `reads` steps (or all prior task/look results when `reads` was omitted).
    for req_step in inputs.reads_steps {
        match inputs.step_texts.iter().find(|(id, _)| id == req_step) {
            Some((_, raw)) => {
                parts.push(format!("[read {req_step}]\n{}", clean(raw)?));
            }
            None => {
                parts.push(format!("[read {req_step}] {req_step} has no result yet"));
            }
        }
    }

    // 3. Its own last result in this run (unless this is a check, which judges anew).
    if !extra.is_check {
        if let Some(own) = extra.own_last_result.filter(|s| !s.trim().is_empty()) {
            parts.push(format!("[own last result]\n{}", clean(own)?));
        }
    }

    // 4. Every open point of the run with its reason (excluding unread open messages).
    let open_pts = open_points::list_points(conn, inputs.run_id)?;
    for pt in open_pts.into_iter().filter(|p| p.is_open()) {
        if pt.kind == OpenPointKind::UnreadableMessage {
            continue;
        }
        parts.push(format!(
            "[open point {}] {}",
            clean(&pt.point_id)?,
            clean(&pt.reason)?
        ));
    }

    // 4b. Previous `blocked` text and previous failed try reason (if any).
    let try_state = get_step_try_state(conn, inputs.run_id, inputs.step_id)?;
    if let Some(blocked) = try_state.last_blocked_text {
        parts.push(format!("[previous blocked reply] {}", clean(&blocked)?));
    }
    if let Some(failed_reason) = try_state.last_failed_reason {
        parts.push(format!(
            "[previous failed try reason] {}",
            clean(&failed_reason)?
        ));
    }

    // 5. Person's words (newest first from caller/store) and active wishes/prohibitions.
    for raw_w in inputs.person_words {
        parts.push(format!("[person words] {}", clean(raw_w)?));
    }
    let wishes: Vec<Wish> = open_wish::list_wishes(conn, inputs.run_id)?;
    for line in open_wish::format_wishes_for_step(&wishes) {
        parts.push(clean(&line)?);
    }

    // 6. Changed files for a check step.
    if extra.is_check {
        if let Some(changed) = extra
            .changed_files_summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("[changed files]\n{}", clean(changed)?));
        }
    }

    // 6b. State fields requested via `reads_state` (Test D): declaration + current value.
    if !extra.state_entries.is_empty() {
        let mut lines = Vec::with_capacity(extra.state_entries.len());
        for (name, decl, val) in extra.state_entries {
            let decl_str = serde_json::to_string(decl).unwrap_or_else(|_| "{}".to_owned());
            let val_str = serde_json::to_string(val).unwrap_or_else(|_| "null".to_owned());
            lines.push(format!(
                "- {} (declaration: {}): {}",
                clean(name)?,
                clean(&decl_str)?,
                clean(&val_str)?
            ));
        }
        parts.push(format!("[state]\n{}", lines.join("\n")));
    }

    // 7. Project areas (for any task/check that may read the project).
    if let Some(areas) = inputs.project_areas_summary {
        parts.push(format!("[project areas]\n{}", clean(areas)?));
    } else if extra.may_read_project {
        parts.push("[project areas]\nThe areas can't be listed".to_owned());
    }

    // 8. Program output: the ONLY part allowed to be capped, retaining the TAIL (CONTRACT line
    //    308) with an explicit omission notice.
    if let Some(raw_out) = inputs.program_output {
        let cleaned = clean(raw_out)?;
        if cleaned.len() > inputs.max_program_output_bytes {
            let mut start = cleaned
                .len()
                .saturating_sub(inputs.max_program_output_bytes);
            while start < cleaned.len() && !cleaned.is_char_boundary(start) {
                start += 1;
            }
            let omitted = start;
            parts.push(format!(
                "[program output]\n[... {omitted} bytes omitted ...]\n{}",
                &cleaned[start..]
            ));
        } else {
            parts.push(format!("[program output]\n{cleaned}"));
        }
    }

    // 9. Reply format & allowed result words (W1c): tell the AI the exact option words declared
    //    by this stage, which words mean only a partial result, and how to report the chosen word.
    if !extra.stage_options.is_empty() {
        let mut fmt_lines = Vec::new();
        fmt_lines.push(format!(
            "Allowed result words: {}",
            extra.stage_options.join(", ")
        ));
        if !extra.partly_options.is_empty() {
            fmt_lines.push(format!(
                "Partial-result words (only a part completed): {}",
                extra.partly_options.join(", ")
            ));
        }
        fmt_lines.push(
            "End your reply with a final line `RESULT: <word>` using exactly one of the allowed \
             result words above (or reply with JSON `{\"result\": \"<word>\", \"text\": \"...\"}`)."
                .to_owned(),
        );
        parts.push(format!("[reply_format]\n{}", fmt_lines.join("\n")));
    }

    let joined = parts.join("\n\n");
    if joined.len() > inputs.max_total_brief_bytes {
        return Ok(AssembledBrief::TooLongForAi {
            total_bytes: joined.len(),
            max_bytes: inputs.max_total_brief_bytes,
        });
    }
    Ok(AssembledBrief::Ready { text: joined })
}

/// Assembles a step's full context (`what-a-step-gets`, tests 15, 19, 21, 24, 33):
/// - Every `record` note of this run oldest-first (marking late-no withdrawals).
/// - Every step named in `reads_steps` (rendering `"not made"` when it has produced nothing yet,
///   blocking no answer).
/// - Active wishes & prohibitions from `open_wish::format_wishes_for_step`.
/// - Previous `blocked` text (if any) alongside person words.
/// - Project areas summary (if provided).
/// - Program output capped at `max_program_output_bytes` with an explicit omission notice.
/// - Every part scrubbed for `private_values`; NO silent truncation of non-output parts.
pub fn assemble_step_brief(
    conn: &Connection,
    inputs: &StepBriefInputs<'_>,
) -> Result<AssembledBrief> {
    let mut parts: Vec<String> = Vec::new();

    // 1. Every `record` note of this run, oldest first.
    let notes = list_record_notes_oldest_first(conn, inputs.run_id)?;
    for (_seq, step_id, note, withdrawn) in notes {
        if withdrawn {
            parts.push(format!("[record {step_id} — withdrawn by late no] {note}"));
        } else {
            parts.push(format!("[record {step_id}] {note}"));
        }
    }

    // 2. Requested `reads` steps; missing step says "not made" and blocks nothing.
    for req_step in inputs.reads_steps {
        match inputs.step_texts.iter().find(|(id, _)| id == req_step) {
            Some((_, raw)) => {
                let cleaned = safety::scan_and_clean(raw, inputs.private_values)
                    .map_err(|e| WorkflowError::invalid(e.reason))?
                    .text;
                parts.push(format!("[read {req_step}]\n{cleaned}"));
            }
            None => {
                parts.push(format!("[read {req_step}] not made"));
            }
        }
    }

    // 3. Active wishes and prohibitions.
    let wishes: Vec<Wish> = open_wish::list_wishes(conn, inputs.run_id)?;
    for line in open_wish::format_wishes_for_step(&wishes) {
        parts.push(line);
    }

    // 4. Previous `blocked` text (if any) and person words.
    let try_state = get_step_try_state(conn, inputs.run_id, inputs.step_id)?;
    if let Some(blocked) = try_state.last_blocked_text {
        parts.push(format!("[previous blocked reply] {blocked}"));
    }
    for raw_w in inputs.person_words {
        let cleaned = safety::scan_and_clean(raw_w, inputs.private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text;
        parts.push(format!("[person words] {cleaned}"));
    }

    // 5. Project areas (already git-derived; scrubbed defensively).
    if let Some(areas) = inputs.project_areas_summary {
        let cleaned = safety::scan_and_clean(areas, inputs.private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text;
        parts.push(format!("[project areas]\n{cleaned}"));
    }

    // 6. Program output: the ONLY part allowed to be capped, retaining the TAIL (CONTRACT line
    //    308) with an explicit omission notice.
    if let Some(raw_out) = inputs.program_output {
        let cleaned = safety::scan_and_clean(raw_out, inputs.private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text;
        if cleaned.len() > inputs.max_program_output_bytes {
            let mut start = cleaned
                .len()
                .saturating_sub(inputs.max_program_output_bytes);
            while start < cleaned.len() && !cleaned.is_char_boundary(start) {
                start += 1;
            }
            let omitted = start;
            parts.push(format!(
                "[program output]\n[... {omitted} bytes omitted ...]\n{}",
                &cleaned[start..]
            ));
        } else {
            parts.push(format!("[program output]\n{cleaned}"));
        }
    }

    let joined = parts.join("\n\n");
    if joined.len() > inputs.max_total_brief_bytes {
        return Ok(AssembledBrief::TooLongForAi {
            total_bytes: joined.len(),
            max_bytes: inputs.max_total_brief_bytes,
        });
    }
    Ok(AssembledBrief::Ready { text: joined })
}
