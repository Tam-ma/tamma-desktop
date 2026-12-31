//! Guarantee 12 (`what-the-orchestrator-gets`): input boundary, handover lock, `means`
//! enforcement, and post-Orchestrator last look before any Orchestrator choice takes effect.
//!
//! Rules enforced here:
//! - The Orchestrator receives the app's own `"Still open: …"` / `"Nothing is open"` /
//!   `"It can't be read what is open"` line with the question; for an open message it receives
//!   ONLY that there is one (`"an open message"`), never the message's text.
//! - The Orchestrator NEVER takes a choice that takes words (`WordsRequirement != None`), NEVER
//!   answers a question whose subject has an active refusal, and NEVER accepts when any open point
//!   exists or cannot be read.
//! - After the Orchestrator hands over (including when open points cannot be read), BOTH the
//!   Orchestrator and automation levels stay out (`blocks_v1_orc_handovers`) until the person
//!   answers a question, points card, or failed-step card.
//! - Before an Orchestrator choice takes effect, a post-Orchestrator last look under the per-run
//!   lock reads durable state directly (`blocks_v1_run_state` stop/late-no/pending-message and
//!   `blocks_v1_withdrawals` for `start_id`) so concurrent events cannot escape the check.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::error::{Result, WorkflowError};

use super::approvals::OpenPointKind;
use super::choice_with_words::WordsRequirement;
use super::one_move::{self, global_run_locks};
use super::open_points;
use super::refusals;
use super::safety;

/// Ensures `blocks_v1_orc_handovers` table exists.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_orc_handovers (
            run_id TEXT PRIMARY KEY,
            reason TEXT NOT NULL,
            handed_over_at TEXT NOT NULL
        );",
    )?;
    Ok(())
}

/// Scrubbed input package handed to the Orchestrator for a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorQuestionInput {
    pub question_id: String,
    pub question_text: String,
    /// App's own unfolded status line (`"Still open: …"`, `"Nothing is open"`, or
    /// `"It can't be read what is open"`). For an open message or wish, never leaks raw person
    /// message text.
    pub status_line: String,
    /// True when a person message is waiting; the message's text is NEVER passed to the
    /// Orchestrator.
    pub has_open_message: bool,
}

/// Builds the Orchestrator's status line without disclosing raw person message text:
/// - `OpenPointKind::Message` and `OpenPointKind::UnreadableMessage` contribute only
///   `"an open message"` (never the person's text).
/// - `OpenPointKind::Wish` contributes only `"an open wish"` (never raw person words).
/// - Other open points contribute their scrubbed reason.
fn orchestrator_status_line(conn: &Connection, run_id: &str, has_open_message: bool) -> String {
    match open_points::list_points(conn, run_id) {
        Ok(pts) => {
            let mut items: Vec<String> = Vec::new();
            let mut saw_message = false;
            for pt in pts.into_iter().filter(|p| p.is_open()) {
                match pt.kind {
                    OpenPointKind::UnreadableMessage => {
                        if !saw_message {
                            items.push("an open message".to_owned());
                            saw_message = true;
                        }
                    }
                    OpenPointKind::Wish => {
                        items.push("an open wish".to_owned());
                    }
                    _ => items.push(pt.reason),
                }
            }
            if has_open_message && !saw_message {
                items.push("an open message".to_owned());
            }
            if items.is_empty() {
                "Nothing is open".to_owned()
            } else {
                format!("Still open: {}", items.join("; "))
            }
        }
        Err(_) => "It can't be read what is open".to_owned(),
    }
}

/// Builds the scrubbed input package for the Orchestrator.
pub fn build_orchestrator_input(
    conn: &Connection,
    run_id: &str,
    question_id: &str,
    raw_question_text: &str,
    private_values: &[String],
) -> Result<OrchestratorQuestionInput> {
    let cleaned_q = safety::scan_and_clean(raw_question_text, private_values)
        .map_err(|e| WorkflowError::invalid(e.reason))?
        .text;
    let move_state = one_move::load_state(conn, run_id)?;
    let has_open_message = move_state.pending_message.is_some();
    let status_line = orchestrator_status_line(conn, run_id, has_open_message);
    Ok(OrchestratorQuestionInput {
        question_id: question_id.to_owned(),
        question_text: cleaned_q,
        status_line,
        has_open_message,
    })
}

/// Records an active handover so BOTH the Orchestrator and automation levels stay out until the
/// person answers a question, points card, or failed-step card.
pub fn record_handover(conn: &mut Connection, run_id: &str, reason: &str, now: &str) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
             VALUES (?1, ?2, ?3)",
            params![run_id, reason, now],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Returns `true` when the run is currently handed over to the person (neither the Orchestrator
/// nor an automation level may decide).
pub fn is_handed_over(conn: &Connection, run_id: &str) -> Result<bool> {
    let row: Option<String> = conn
        .query_row(
            "SELECT reason FROM blocks_v1_orc_handovers WHERE run_id = ?1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.is_some())
}

/// What kind of card the person answered to lift an active handover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonCardKind {
    Question,
    PointsCard,
    FailedStepCard,
}

/// Clears the active handover inside an existing transaction once the person answers a question,
/// points card, or failed-step card (T3: CONTRACT lines 56 & 209).
pub fn clear_handover_on_person_answer_in_tx(
    tx: &Connection,
    run_id: &str,
    _card: PersonCardKind,
) -> Result<()> {
    tx.execute(
        "DELETE FROM blocks_v1_orc_handovers WHERE run_id = ?1",
        params![run_id],
    )?;
    Ok(())
}

/// Clears the active handover once the person answers a question, points card, or failed-step card.
pub fn clear_handover_on_person_answer(
    conn: &mut Connection,
    run_id: &str,
    card: PersonCardKind,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        clear_handover_on_person_answer_in_tx(&tx, run_id, card)?;
        tx.commit()?;
        Ok(())
    })
}

/// Result of the post-Orchestrator last look before applying an Orchestrator choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestratorDecisionOutcome {
    /// Choice passed the last look and was committed atomically under the per-run lock.
    ApplyChoice { choice: String },
    /// Must hand over to the person (handover recorded durably).
    HandoverToPerson { reason: &'static str },
    /// A stop, late-no, withdrawal, or person message arrived while the Orchestrator was thinking:
    /// discard the Orchestrator's choice without applying it.
    DiscardedRace { reason: &'static str },
}

/// Performs the post-Orchestrator last look under the per-run lock and an `IMMEDIATE` transaction,
/// reading durable stop/late-no/pending-message state and `blocks_v1_withdrawals` for `start_id`
/// inside the lock and invoking `commit_choice` inside the SAME transaction before releasing the
/// lock so no concurrent event can race between check and apply.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_orchestrator_choice<F>(
    conn: &mut Connection,
    run_id: &str,
    start_id: &str,
    question_id: &str,
    subject_id: &str,
    choice: &str,
    choice_means_accept: bool,
    choice_words_requirement: WordsRequirement,
    now: &str,
    commit_choice: F,
) -> Result<OrchestratorDecisionOutcome>
where
    F: FnOnce(&rusqlite::Transaction<'_>) -> Result<()>,
{
    global_run_locks().with_lock(run_id, || -> Result<OrchestratorDecisionOutcome> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1. Post-Orchestrator last look against durable state inside the IMMEDIATE lock.
        let move_state = one_move::load_state(&tx, run_id)?;
        if move_state.stopped_by_person || move_state.late_no_stop_pressed {
            return Ok(OrchestratorDecisionOutcome::DiscardedRace {
                reason: "stop button was pressed while orchestrator was thinking",
            });
        }
        if move_state.late_no_hold {
            return Ok(OrchestratorDecisionOutcome::DiscardedRace {
                reason: "late no arrived while orchestrator was thinking",
            });
        }
        let withdrawal_outcome: Option<String> = tx
            .query_row(
                "SELECT outcome FROM blocks_v1_withdrawals WHERE run_id = ?1 AND start_id = ?2",
                params![run_id, start_id],
                |r| r.get(0),
            )
            .optional()?;
        if withdrawal_outcome.as_deref().is_some_and(|o| o != "result_accepted") {
            tx.execute(
                "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
                 VALUES (?1, 'withdrawal', ?2)",
                params![run_id, now],
            )?;
            tx.commit()?;
            return Ok(OrchestratorDecisionOutcome::DiscardedRace {
                reason: "permission or account was taken back while orchestrator was thinking",
            });
        }
        if move_state.pending_message.is_some() {
            tx.execute(
                "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
                 VALUES (?1, 'open_message', ?2)",
                params![run_id, now],
            )?;
            tx.commit()?;
            return Ok(OrchestratorDecisionOutcome::HandoverToPerson {
                reason: "person message is waiting",
            });
        }

        // 2. Existing handover lock keeps Orchestrator out until the person answers.
        if is_handed_over(&tx, run_id)? {
            return Ok(OrchestratorDecisionOutcome::HandoverToPerson {
                reason: "run is handed over to the person",
            });
        }

        // 3. Choice with words -> Orchestrator never takes it.
        if choice_words_requirement != WordsRequirement::None {
            tx.execute(
                "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
                 VALUES (?1, 'choice_with_words', ?2)",
                params![run_id, now],
            )?;
            tx.commit()?;
            return Ok(OrchestratorDecisionOutcome::HandoverToPerson {
                reason: "orchestrator never takes a choice that takes words",
            });
        }

        // 4. Active refusal on subject or question -> hand over to person.
        if refusals::is_text_refused(&tx, run_id, subject_id)?
            || refusals::is_text_refused(&tx, run_id, question_id)?
        {
            tx.execute(
                "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
                 VALUES (?1, 'subject_refused', ?2)",
                params![run_id, now],
            )?;
            tx.commit()?;
            return Ok(OrchestratorDecisionOutcome::HandoverToPerson {
                reason: "subject was previously refused by the person",
            });
        }

        // 5. `means` acceptance check: if choice accepts work, fail closed AND persist handover
        //    when any open point exists or open points cannot be read.
        if choice_means_accept {
            match open_points::list_points(&tx, run_id) {
                Ok(pts) if pts.iter().any(|p| p.is_open()) => {
                    tx.execute(
                        "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
                         VALUES (?1, 'open_points', ?2)",
                        params![run_id, now],
                    )?;
                    tx.commit()?;
                    return Ok(OrchestratorDecisionOutcome::HandoverToPerson {
                        reason: "open points remain",
                    });
                }
                Err(_) => {
                    tx.execute(
                        "INSERT OR REPLACE INTO blocks_v1_orc_handovers (run_id, reason, handed_over_at)
                         VALUES (?1, 'open_points_unreadable', ?2)",
                        params![run_id, now],
                    )?;
                    tx.commit()?;
                    return Ok(OrchestratorDecisionOutcome::HandoverToPerson {
                        reason: "open points could not be read",
                    });
                }
                Ok(_) => {}
            }
        }

        // Apply the choice inside the SAME IMMEDIATE transaction before releasing the lock.
        commit_choice(&tx)?;
        tx.commit()?;
        Ok(OrchestratorDecisionOutcome::ApplyChoice {
            choice: choice.to_owned(),
        })
    })
}
