//! Guarantee 11 (`choice-with-words`): validation of `takes_words` choices, Orchestrator and
//! automation-level exclusion, private-value scrubbing, durable retention of words until an AI
//! receives them (even across `look`/`record` steps), `no` with words racing a file change, and
//! scoped reset of the Orchestrator help count.
//!
//! Rules enforced here:
//! - Neither the Orchestrator nor an automation level EVER takes a choice that takes words (only
//!   the person may take a choice with words).
//! - Words are scrubbed for private values before persisting or showing on any card.
//! - Words stay queued until an AI step actually receives them, even if `look` or `record` steps
//!   run in between.
//! - A `no` with words while a file changes (test 12):
//!   - If the file changed BEFORE the answer was handled: the `no` still counts (durably recorded
//!     in `blocks_v1_refusals`), the scrubbed words become an open wish, no step starts, and the
//!     question comes again with the new work.
//!   - If the answer was saved FIRST: its way is taken and the next AI step gets the words.
//! - Person's words on a flow question (tests 22 & 25) reset ONLY the Orchestrator's help count,
//!   and ONLY for the step its way comes to first (never for answers without words, level answers,
//!   or Orchestrator answers).

use rusqlite::{params, Connection, TransactionBehavior};

use crate::error::{Result, WorkflowError};

use super::approvals::Answerer;
use super::one_move::global_run_locks;
use super::refusals;
use super::safety;

/// Ensures `blocks_v1_pending_words` table exists.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_pending_words (
            run_id TEXT NOT NULL,
            word_id TEXT NOT NULL,
            question_id TEXT NOT NULL,
            choice TEXT NOT NULL,
            words TEXT NOT NULL,
            delivered_to_ai INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            PRIMARY KEY (run_id, word_id)
        );",
    )?;
    Ok(())
}

/// Requirement for words on a card choice (`takes_words` in `blocks.v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordsRequirement {
    None,
    MayStayEmpty,
    MustBeFilled,
}

/// Outcome of handling a choice with words under the per-run lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceWithWordsOutcome {
    /// Orchestrator attempted to take a choice that takes words -> must hand over to person.
    OrchestratorCannotTakeWords,
    /// Automation level attempted to take a choice that takes words -> must ask person.
    LevelCannotTakeWords,
    /// Choice requires non-empty words (`must_be_filled`) and none were given.
    WordsRequired,
    /// File changed before the `no` with words was handled: the `no` STILL counts (durably
    /// recorded in `blocks_v1_refusals`), the scrubbed words are recorded as an open wish, no step
    /// starts, and the question is re-asked with the new work.
    NoWithWordsReaskAfterChange { wish_id: String },
    /// Answer saved cleanly: words are durably retained until an AI step receives them (surviving
    /// intermediate `look`/`record` steps), and `resets_orchestrator_help_for_first_step` indicates
    /// whether the Orchestrator's help count resets for the first step reached next.
    Accepted {
        word_id: Option<String>,
        resets_orchestrator_help_for_first_step: bool,
    },
}

/// Validates, scrubs, and durably records a choice with words under the per-run lock.
#[allow(clippy::too_many_arguments)]
pub fn handle_choice_with_words(
    conn: &mut Connection,
    run_id: &str,
    word_id: &str,
    question_id: &str,
    choice: &str,
    is_no: bool,
    requirement: WordsRequirement,
    words: Option<&str>,
    answered_by: Answerer,
    content_changed_before_handling: bool,
    private_values: &[String],
    now: &str,
) -> Result<ChoiceWithWordsOutcome> {
    if requirement != WordsRequirement::None {
        match answered_by {
            Answerer::Orchestrator => {
                return Ok(ChoiceWithWordsOutcome::OrchestratorCannotTakeWords);
            }
            Answerer::Level => {
                return Ok(ChoiceWithWordsOutcome::LevelCannotTakeWords);
            }
            Answerer::Person => {}
        }
    }

    let trimmed = words.map(str::trim).filter(|s| !s.is_empty());
    if requirement == WordsRequirement::MustBeFilled && trimmed.is_none() {
        return Ok(ChoiceWithWordsOutcome::WordsRequired);
    }

    let cleaned_words = match trimmed {
        Some(raw) => Some(
            safety::scan_and_clean(raw, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?
                .text,
        ),
        None => None,
    };

    // Test 12: `no` with words while a file changed before handling -> the `no` counts durably,
    // scrubbed words become an open wish, no step starts, and the question comes again with the
    // new work.
    if is_no && content_changed_before_handling {
        if let Some(w) = cleaned_words.as_deref() {
            let wish_id = format!("no-words:{word_id}");
            global_run_locks().with_lock(run_id, || -> Result<()> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                refusals::record_no_to_text(&tx, run_id, question_id, w, now)?;
                tx.execute(
                    "INSERT OR REPLACE INTO blocks_v1_wishes (
                        run_id, wish_id, words, forbids, as_info_only, task_settled, created_at
                    ) VALUES (?1, ?2, ?3, NULL, 0, 0, ?4)",
                    params![run_id, wish_id, w, now],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO blocks_v1_open_points (
                        run_id, point_id, kind, reason, subject_key, subject_version,
                        settled_for_version, settled_for_good, showable, created_at
                    ) VALUES (?1, ?2, 'wish', ?3, ?4, 1, NULL, 0, 1, ?5)",
                    params![
                        run_id,
                        format!("wish:{wish_id}"),
                        format!("open wish from no: {w}"),
                        wish_id,
                        now,
                    ],
                )?;
                tx.commit()?;
                Ok(())
            })?;
            return Ok(ChoiceWithWordsOutcome::NoWithWordsReaskAfterChange { wish_id });
        }
    }

    let saved_id = if let Some(w) = cleaned_words.as_deref() {
        global_run_locks().with_lock(run_id, || -> Result<()> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT OR REPLACE INTO blocks_v1_pending_words (
                    run_id, word_id, question_id, choice, words, delivered_to_ai, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
                params![run_id, word_id, question_id, choice, w, now],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        Some(word_id.to_owned())
    } else {
        None
    };

    // Tests 22 & 25: ONLY an answer by the person with non-empty words resets the Orchestrator's
    // help count, and ONLY for the first step its way leads to.
    let resets_orc = answered_by == Answerer::Person && cleaned_words.is_some();

    Ok(ChoiceWithWordsOutcome::Accepted {
        word_id: saved_id,
        resets_orchestrator_help_for_first_step: resets_orc,
    })
}

/// Cleans and persists pending person words inside an existing `IMMEDIATE` transaction so
/// `ask` answers, driver state, and pending words commit atomically in ONE write.
#[allow(clippy::too_many_arguments)]
pub fn save_pending_words_in_tx(
    tx: &Connection,
    run_id: &str,
    word_id: &str,
    question_id: &str,
    choice: &str,
    raw_words: &str,
    private_values: &[String],
    now: &str,
) -> Result<Option<String>> {
    let trimmed = raw_words.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let cleaned = safety::scan_and_clean(trimmed, private_values)
        .map_err(|e| WorkflowError::invalid(e.reason))?
        .text;
    tx.execute(
        "INSERT OR REPLACE INTO blocks_v1_pending_words (
            run_id, word_id, question_id, choice, words, delivered_to_ai, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
        params![run_id, word_id, question_id, choice, cleaned, now],
    )?;
    Ok(Some(word_id.to_owned()))
}

/// Lists ALL recorded person words for `run_id` newest-first (`ORDER BY created_at DESC, rowid
/// DESC`) with their `(question_id, choice, words)` context, regardless of whether an earlier AI
/// step already saw them (CONTRACT: every step gets the person's earlier words newest-first with
/// which question each came from).
pub fn list_all_person_words_newest_first(
    conn: &Connection,
    run_id: &str,
) -> Result<Vec<(String, String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT question_id, choice, words
         FROM blocks_v1_pending_words
         WHERE run_id = ?1
         ORDER BY created_at DESC, rowid DESC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Returns all pending words that have not yet been delivered to an AI step.
/// Intermediate `look` and `record` steps MUST NOT mark these delivered.
pub fn undelivered_words(conn: &Connection, run_id: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT word_id, words
         FROM blocks_v1_pending_words
         WHERE run_id = ?1 AND delivered_to_ai = 0
         ORDER BY created_at ASC, word_id ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Marks pending words as delivered once an AI step actually receives them.
pub fn mark_words_delivered_to_ai(
    conn: &mut Connection,
    run_id: &str,
    word_ids: &[String],
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for wid in word_ids {
            tx.execute(
                "UPDATE blocks_v1_pending_words
                 SET delivered_to_ai = 1
                 WHERE run_id = ?1 AND word_id = ?2",
                params![run_id, wid],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}
