//! Guarantee 3 (`yes-to-what-was-shown`): question identity, binding every answer to the exact
//! cleaned text and open points shown on the card, atomic `(answer, next_step)` persistence, and
//! strict rules on what the tick ("Take these as they are") may settle.

use rusqlite::{params, Connection};

use crate::error::Result;

/// Who gave the answer to a card/question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answerer {
    Person,
    Level,
    Orchestrator,
}

impl Answerer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Level => "level",
            Self::Orchestrator => "orchestrator",
        }
    }
}

/// Kind of open point standing on a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenPointKind {
    Failed,
    NotDone,
    Check,
    Part,
    Refused,
    Limit,
    Wish,
    HandedOver,
    /// An unreadable message is NEVER settled by a tick on any card.
    UnreadableMessage,
}

/// One open point snapshot as shown on a card.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OpenPointSnapshot {
    pub point_id: String,
    pub kind: OpenPointKind,
    pub version: u32,
}

/// Identity and shown snapshot of an open card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownCard {
    pub question_id: String,
    pub run_id: String,
    pub step_id: String,
    pub shown_version: u32,
    pub shown_digest: String,
    /// False when the work could not be shown (e.g. missing/unreadable/uncleanable).
    /// No `yes`, tick, level, or Orchestrator may accept work when `work_showable == false`.
    pub work_showable: bool,
    /// Exact open points rendered on this card.
    pub open_points: Vec<OpenPointSnapshot>,
    /// Whether this card is the dedicated "points" card ("Take it as it is").
    pub is_points_card: bool,
    /// Tick default must always be `false` (never pre-checked).
    pub tick_default: bool,
}

/// Live state of the run's subject and open points at the moment an answer is processed under the
/// run lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWorkSnapshot {
    pub version: u32,
    pub digest: String,
    pub open_points: Vec<OpenPointSnapshot>,
}

/// Answer submitted for a [`ShownCard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardAnswer {
    pub question_id: String,
    pub choice: String,
    pub is_yes: bool,
    pub tick_checked: bool,
    pub words: Option<String>,
    pub answered_by: Answerer,
    /// True when this answer itself opens a new point (e.g. the person checked the work and said
    /// "not good"): the tick on the same card can NEVER settle that newly opened point.
    pub opens_new_point: bool,
}

/// Result of validating and atomically recording an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// Answer accepted and persisted atomically with `next_step`.
    Accepted {
        next_step: String,
        settled_point_ids: Vec<String>,
        unsettled_point_ids: Vec<String>,
    },
    /// Answer rejected because the work could not be shown (never covered by yes/tick/level/Orc).
    RefusedUnshowable,
    /// Answer voided because the question id did not match or the content/open points changed
    /// since the card was shown; the same question must be asked again with the new content.
    VoidReask { reason: &'static str },
    /// Level or Orchestrator attempted to accept while an open point exists (or tick was set).
    RefusedNeedsPerson { reason: &'static str },
}

/// Ensures the `blocks_v1_answers` table exists (migrating older `question_id`-keyed tables to
/// `answer_id TEXT PRIMARY KEY` so concurrent runs of the same flow and repeated visits to a
/// question never overwrite each other).
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_answers (
            answer_id TEXT PRIMARY KEY,
            question_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            step_id TEXT NOT NULL,
            shown_version INTEGER NOT NULL,
            shown_digest TEXT NOT NULL,
            choice TEXT NOT NULL,
            is_yes INTEGER NOT NULL DEFAULT 0,
            answered_by TEXT NOT NULL,
            next_step TEXT NOT NULL,
            settled_points_json TEXT NOT NULL,
            words TEXT,
            answered_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_orc_handovers (
            run_id TEXT PRIMARY KEY,
            reason TEXT NOT NULL,
            handed_over_at TEXT NOT NULL
        );",
    )?;
    let mut has_answer_id = false;
    {
        let mut stmt = conn.prepare("PRAGMA table_info(blocks_v1_answers)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            if col?.as_str() == "answer_id" {
                has_answer_id = true;
            }
        }
    }
    if !has_answer_id {
        conn.execute_batch(
            "ALTER TABLE blocks_v1_answers RENAME TO blocks_v1_answers_legacy;
             CREATE TABLE blocks_v1_answers (
                answer_id TEXT PRIMARY KEY,
                question_id TEXT NOT NULL,
                run_id TEXT NOT NULL,
                step_id TEXT NOT NULL,
                shown_version INTEGER NOT NULL,
                shown_digest TEXT NOT NULL,
                choice TEXT NOT NULL,
                is_yes INTEGER NOT NULL DEFAULT 0,
                answered_by TEXT NOT NULL,
                next_step TEXT NOT NULL,
                settled_points_json TEXT NOT NULL,
                words TEXT,
                answered_at TEXT NOT NULL
             );
             INSERT INTO blocks_v1_answers (
                answer_id, question_id, run_id, step_id, shown_version, shown_digest,
                choice, is_yes, answered_by, next_step, settled_points_json, words, answered_at
             )
             SELECT run_id || ':' || question_id || ':' || rowid,
                    question_id, run_id, step_id, shown_version, shown_digest,
                    choice, is_yes, answered_by, next_step, settled_points_json, words, answered_at
             FROM blocks_v1_answers_legacy;
             DROP TABLE blocks_v1_answers_legacy;",
        )?;
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_blocks_v1_answers_run_q
            ON blocks_v1_answers (run_id, question_id, answered_at);",
    )?;
    Ok(())
}

/// Validates `answer` against `card` and `live`, and when accepted, persists `(answer, next_step)`
/// atomically in `conn` (which should be inside the caller's SQLite transaction).
pub fn validate_and_record_answer(
    conn: &Connection,
    card: &ShownCard,
    answer: &CardAnswer,
    live: &LiveWorkSnapshot,
    next_step: &str,
    now: &str,
) -> Result<AnswerOutcome> {
    if answer.question_id != card.question_id {
        return Ok(AnswerOutcome::VoidReask {
            reason: "question_id_mismatch",
        });
    }

    // Never allow a yes, tick, level, or Orchestrator to pass work that could not be shown.
    if !card.work_showable
        && (answer.is_yes || answer.tick_checked || answer.answered_by != Answerer::Person)
    {
        return Ok(AnswerOutcome::RefusedUnshowable);
    }

    // A level or the Orchestrator cannot accept while any point is open (nor set the tick),
    // nor while an Orchestrator handover is active on this run.
    if answer.answered_by != Answerer::Person {
        let handed_over: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocks_v1_orc_handovers WHERE run_id = ?1",
            params![card.run_id],
            |r| r.get(0),
        )?;
        if handed_over > 0 {
            return Ok(AnswerOutcome::RefusedNeedsPerson {
                reason: "run_handed_over_to_person",
            });
        }
        // R8: Level cannot act while any point is open (nor set the tick). The Orchestrator
        // cannot accept (`is_yes`) or set the tick while any point is open; non-yes going-back
        // choices are gated by the driver's R8 route check before reaching `validate_and_record_answer`.
        let blocked_by_open_points = !live.open_points.is_empty()
            && (answer.answered_by == Answerer::Level || answer.is_yes);
        if blocked_by_open_points || answer.tick_checked {
            return Ok(AnswerOutcome::RefusedNeedsPerson {
                reason: "open_points_require_person",
            });
        }
    }

    // For any `yes` or checked tick, both the shown version/digest AND the shown open points must
    // still match live; a stale non-yes answer with tick checked cannot settle points either.
    if answer.is_yes || answer.tick_checked {
        if live.version != card.shown_version || live.digest != card.shown_digest {
            return Ok(AnswerOutcome::VoidReask {
                reason: "content_changed",
            });
        }
        if live.open_points != card.open_points {
            return Ok(AnswerOutcome::VoidReask {
                reason: "open_points_changed",
            });
        }
    }

    // Determine which open points from `card` are settled by `tick_checked`:
    // - Only points that stood on `card` and still match `card.shown_version`.
    // - NEVER settles `UnreadableMessage` (except explicit "Take it as it is" on the points card).
    // - NEVER settles a point newly opened by this very card (`answer.opens_new_point`).
    let mut settled_point_ids = Vec::new();
    let mut unsettled_point_ids = Vec::new();
    for pt in &card.open_points {
        let can_settle_unreadable = card.is_points_card && answer.is_yes;
        let settleable = if pt.kind == OpenPointKind::UnreadableMessage {
            can_settle_unreadable
        } else {
            answer.tick_checked && !answer.opens_new_point
        };
        if settleable && live.open_points.contains(pt) {
            settled_point_ids.push(pt.point_id.clone());
        } else {
            unsettled_point_ids.push(pt.point_id.clone());
        }
    }

    let settled_json = serde_json::to_string(&settled_point_ids)?;
    let answer_id = format!(
        "ans:{}:{}:{}",
        card.run_id,
        card.question_id,
        uuid::Uuid::new_v4()
    );
    conn.execute(
        "INSERT INTO blocks_v1_answers (
            answer_id, question_id, run_id, step_id, shown_version, shown_digest,
            choice, is_yes, answered_by, next_step, settled_points_json, words, answered_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            answer_id,
            card.question_id,
            card.run_id,
            card.step_id,
            i64::from(card.shown_version),
            card.shown_digest,
            answer.choice,
            i64::from(answer.is_yes),
            answer.answered_by.as_str(),
            next_step,
            settled_json,
            answer.words,
            now,
        ],
    )?;

    Ok(AnswerOutcome::Accepted {
        next_step: next_step.to_owned(),
        settled_point_ids,
        unsettled_point_ids,
    })
}
