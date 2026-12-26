//! A question to the person comes before Tamma's own next start (#1290).
//!
//! A failed run wakes the Orchestrator, and two wake-ups can read at the same time: one asks
//! the person how to go on while the other starts the work again. [`StartGate::check`] runs in
//! the transaction that starts or resumes the run, so a question stored a moment before is
//! always seen:
//!
//! - a wake-up starts nothing while the person has an open question or a start card about the
//!   same work, or about work it can't tell apart from it,
//! - a wake-up that asked the person starts nothing afterwards, and no turn that asked them
//!   resumes a run afterwards. A turn on the person's own message may still start what they
//!   asked for beside a question of its own ("please confirm the checks"), unless a run they
//!   were asked about is still stopped: which of the two they mean is not clear then. That ends
//!   once a turn on a later message of theirs started or resumed work ([`StartGate::started`]):
//!   what they want next was clear then,
//! - words written before a question about a run was asked don't continue that run, and start
//!   nothing while it is still stopped.
//!
//! Which work a question is about goes by ids, never by its text: the run a wake-up was
//! recorded for, followed back to the first run of the work ([`work_of`]). A question about a
//! run stays open until the person sets that work going again: "Leave it stopped" answers it, and
//! Tamma still doesn't start it. No wake-up can set it going meanwhile, so when that work fails
//! once more, the person did, and the question is over ([`lift`]). One that names no run is
//! open until the person writes after it. What the person starts or asks for is never held back by
//! their open questions.
//!
//! One wake-up per work reads at a time ([`Reading`]): a second failure waits for the first
//! turn to end, and then needs no turn of its own when the person was asked or the work went on.

use std::collections::HashSet;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::error::{Result, WorkflowError};
use crate::service::Workflows;
use tamma_core::ErrorCode;

/// The person has an open question, or a card, about this work.
pub(crate) const PERSON_FIRST: &str = "ORC.START.PERSON_FIRST";

const SAME_WORK: &str = "The person has an open question or a card about this work, so nothing started. It is their decision now. Do not try again: end your turn.";
const UNCLEAR: &str = "The person has an open question or a card in this project, and it is not clear that it is about other work, so nothing started. Do not try again: ask the person with chat.ask if they need to decide more, then end your turn.";
const ASKED_THIS_TURN: &str = "You asked the person a question in this turn, so nothing started. Do not try again: end your turn and wait for their answer.";
const STILL_STOPPED: &str = "You asked the person a question in this turn, and a run they were asked about is still stopped, so nothing started. Do not try again: end your turn and wait for their answer.";
const MOVED_ON: &str = "This run is no longer stopped, or its work was already started again, so nothing started. Do not try again: end your turn.";
const START_WRITTEN_BEFORE: &str = "The person wrote this message before they were asked about a run that is still stopped, so it does not answer that question, and nothing started. Do not try again: tell the person that nothing started and that you wait for their answer, then end your turn.";
const WRITTEN_BEFORE: &str = "The person wrote this message before they were asked about this run, so it does not answer that question, and nothing started. Do not try again: end your turn.";

/// How many runs back the start of a work is looked for.
const MAX_CHAIN: usize = 200;

/// The turn that starts or resumes a run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StartGate<'a> {
    pub project: &'a str,
    /// The message the turn answers.
    pub message_id: &'a str,
    /// The turn answers a wake-up, not a person's message.
    pub wake: bool,
    /// The failed run the wake-up is about.
    pub failed_run: Option<&'a str>,
}

fn refused(message: &str) -> WorkflowError {
    WorkflowError::coded(ErrorCode::Conflict, PERSON_FIRST, message)
}

/// The first run of the work `run` belongs to: a run started again after a failure names the
/// run it follows (`input.asked_from`).
pub(crate) fn work_of(conn: &Connection, run: &str) -> Result<String> {
    let mut at = run.to_owned();
    for _ in 0..MAX_CHAIN {
        let from: Option<String> = conn
            .query_row(
                "SELECT json_extract(params, '$.input.asked_from') FROM workflows WHERE workflow_id = ?1",
                [&at],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        match from {
            Some(from) if from != at => at = from,
            _ => break,
        }
    }
    Ok(at)
}

/// What a question, a card or a start is about, compared with another one's work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Same {
    Yes,
    No,
    Unclear,
}

fn compare(a: Option<&str>, b: Option<&str>) -> Same {
    match (a, b) {
        (Some(a), Some(b)) if a == b => Same::Yes,
        (Some(_), Some(_)) => Same::No,
        _ => Same::Unclear,
    }
}

/// A question asked in the project's chat that is not over.
struct Question {
    seq: i64,
    /// The failed run it was asked for.
    run: Option<String>,
    work: Option<String>,
    /// The person wrote after it, with it in view.
    replied: bool,
    /// Work was started for them since, on a message they wrote with it in view.
    overtaken: bool,
}

fn questions(conn: &Connection, project: &str) -> Result<Vec<Question>> {
    // A message that waited in the chat queue replies only to what was there when it was
    // written.
    let mut stmt = conn.prepare(
        "SELECT q.seq, json_extract(t.body, '$.workflow_id'),
                EXISTS(SELECT 1 FROM orc_messages m
                       WHERE m.project_id = q.project_id AND m.channel = 'chat'
                         AND m.kind = 'user' AND m.seq > q.seq
                         AND COALESCE(json_extract(m.body, '$.person'), 1) = 1
                         AND COALESCE(json_extract(m.body, '$.seen_seq'), m.seq) >= q.seq),
                json_extract(q.body, '$.overtaken') IS NOT NULL
         FROM orc_messages q
         LEFT JOIN orc_messages t ON t.message_id = q.causation_id AND t.channel = 'trigger'
         WHERE q.project_id = ?1 AND q.channel = 'chat' AND q.kind = 'orc'
           AND json_extract(q.body, '$.asks') = 1
           AND json_extract(q.body, '$.lifted') IS NULL",
    )?;
    let rows = stmt
        .query_map([project], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(seq, run, replied, overtaken)| {
            Ok(Question {
                seq,
                work: run.as_deref().map(|run| work_of(conn, run)).transpose()?,
                run,
                replied,
                overtaken,
            })
        })
        .collect()
}

/// The person's messages a run or a card answers.
fn request_ids(input: &Value) -> HashSet<String> {
    input["request_messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect()
}

/// How the work of the start card with `input` compares with `work`.
fn card_compares(conn: &Connection, input: &Value, work: Option<&str>) -> Result<Same> {
    if let Some(from) = input["asked_from"].as_str() {
        return Ok(compare(Some(&work_of(conn, from)?), work));
    }
    let Some(work) = work else {
        return Ok(Same::Unclear);
    };
    // A card for a request of the person's: the request's own messages tell.
    let params: Option<String> = conn
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id = ?1",
            [work],
            |r| r.get(0),
        )
        .optional()?;
    let params: Value = params
        .and_then(|p| serde_json::from_str(&p).ok())
        .unwrap_or(Value::Null);
    let (card, run) = (request_ids(input), request_ids(&params["input"]));
    Ok(if card.is_empty() || run.is_empty() {
        Same::Unclear
    } else if card.is_disjoint(&run) {
        Same::No
    } else {
        Same::Yes
    })
}

/// Whether the person has something open that `work` (`None`: not known) must wait for.
fn with_person(conn: &Connection, project: &str, work: Option<&str>) -> Result<Same> {
    let mut found = Same::No;
    for q in questions(conn, project)? {
        match compare(q.work.as_deref(), work) {
            Same::Yes => return Ok(Same::Yes),
            Same::Unclear if !q.replied => found = Same::Unclear,
            _ => {}
        }
    }
    let mut stmt = conn.prepare(
        "SELECT body FROM orc_messages
         WHERE project_id = ?1 AND kind = 'start.proposal' AND state IN ('recorded', 'approving')",
    )?;
    let cards = stmt
        .query_map([project], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for card in cards {
        let card: Value = serde_json::from_str(&card).unwrap_or(Value::Null);
        match card_compares(conn, &card["input"], work)? {
            Same::Yes => return Ok(Same::Yes),
            Same::Unclear => found = Same::Unclear,
            Same::No => {}
        }
    }
    Ok(found)
}

/// Whether `run` waits for the person on a card of its own.
fn run_waits(conn: &Connection, run: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM bookmarks WHERE workflow_id = ?1 AND closed_at IS NULL)
             OR EXISTS(SELECT 1 FROM dev_runs WHERE work_workflow_id = ?1
                       AND status = 'active' AND phase = 'human' AND wait IS NOT NULL)
             OR EXISTS(SELECT 1 FROM requirements_runs WHERE work_workflow_id = ?1
                       AND status = 'active' AND phase = 'human' AND wait IS NOT NULL)",
        [run],
        |r| r.get(0),
    )?)
}

/// Whether the failed `run` was continued, or its work started again.
fn moved_on(conn: &Connection, run: &str) -> Result<bool> {
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM workflows WHERE workflow_id = ?1",
            [run],
            |r| r.get(0),
        )
        .optional()?;
    Ok(status.is_some_and(|s| s != "failed")
        || conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflows
             WHERE dry_run = 0 AND json_extract(params, '$.input.asked_from') = ?1)",
            [run],
            |r| r.get(0),
        )?)
}

/// Whether a run the person was asked about, with a question `counts` takes, is still stopped
/// and nothing was started for them since. "Leave it stopped" leaves it stopped.
fn still_stopped(
    conn: &Connection,
    project: &str,
    counts: impl Fn(&Question) -> bool,
) -> Result<bool> {
    for q in questions(conn, project)? {
        if q.overtaken || !counts(&q) {
            continue;
        }
        if let Some(run) = &q.run {
            if !moved_on(conn, run)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Work was started for the person with everything up to `seen` in view: the questions about
/// stopped runs up to there no longer hold a start on their own messages. Wake-ups are held as
/// before.
pub(crate) fn overtake(conn: &Connection, project: &str, seen: i64) -> Result<()> {
    for q in questions(conn, project)? {
        if q.run.is_some() && !q.overtaken && q.seq <= seen {
            conn.execute(
                "UPDATE orc_messages SET body = json_set(body, '$.overtaken', 1) WHERE seq = ?1",
                [q.seq],
            )?;
        }
    }
    Ok(())
}

impl StartGate<'_> {
    /// Refuses the start (or the card that proposes it), or the resume of `resumes`, while the
    /// person comes first. Runs in the transaction that starts, proposes or resumes.
    pub(crate) fn check(&self, conn: &Connection, resumes: Option<&str>) -> Result<()> {
        let asked: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM orc_messages
             WHERE project_id = ?1 AND channel = 'chat' AND kind = 'orc' AND causation_id = ?2
               AND json_extract(body, '$.asks') = 1)",
            params![self.project, self.message_id],
            |r| r.get(0),
        )?;
        if asked {
            if self.wake || resumes.is_some() {
                return Err(refused(ASKED_THIS_TURN));
            }
            if still_stopped(conn, self.project, |_| true)? {
                return Err(refused(STILL_STOPPED));
            }
        }
        if !self.wake {
            return match resumes {
                Some(run) => self.check_written(conn, run),
                None => {
                    let seen = self.seen(conn)?;
                    if still_stopped(conn, self.project, |q| q.seq > seen)? {
                        return Err(refused(START_WRITTEN_BEFORE));
                    }
                    Ok(())
                }
            };
        }
        if let Some(run) = self.failed_run {
            if moved_on(conn, run)? {
                return Err(refused(MOVED_ON));
            }
        }
        for run in [resumes, self.failed_run].into_iter().flatten() {
            if run_waits(conn, run)? {
                return Err(refused(SAME_WORK));
            }
        }
        let work = resumes
            .or(self.failed_run)
            .map(|run| work_of(conn, run))
            .transpose()?;
        match with_person(conn, self.project, work.as_deref())? {
            Same::Yes => Err(refused(SAME_WORK)),
            Same::Unclear => Err(refused(UNCLEAR)),
            Same::No => Ok(()),
        }
    }

    /// The turn started or resumed work (never a card alone: it waits). On the person's own
    /// message that ends what [`STILL_STOPPED`] holds ([`overtake`]).
    pub(crate) fn started(&self, conn: &Connection) -> Result<()> {
        if self.wake {
            return Ok(());
        }
        overtake(conn, self.project, self.seen(conn)?)
    }

    /// The last thing in the chat the person could see when they wrote the message.
    fn seen(&self, conn: &Connection) -> Result<i64> {
        Ok(conn
            .query_row(
                "SELECT COALESCE(json_extract(body, '$.seen_seq'), seq) FROM orc_messages
                 WHERE message_id = ?1",
                [self.message_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(i64::MAX))
    }

    /// Refuses to continue `run` for words written before the person was asked about it.
    fn check_written(&self, conn: &Connection, run: &str) -> Result<()> {
        let seen = self.seen(conn)?;
        let work = work_of(conn, run)?;
        if questions(conn, self.project)?
            .iter()
            .any(|q| q.seq > seen && q.work.as_deref() == Some(work.as_str()))
        {
            return Err(refused(WRITTEN_BEFORE));
        }
        Ok(())
    }
}

/// The work of `run` failed once more: the person set it going after they were asked, so the
/// questions about it are over. In the transaction that records the failure.
pub(crate) fn lift(conn: &Connection, project: &str, run: &str) -> Result<()> {
    let work = work_of(conn, run)?;
    for q in questions(conn, project)? {
        if q.work.as_deref() == Some(work.as_str()) {
            conn.execute(
                "UPDATE orc_messages SET body = json_set(body, '$.lifted', ?2) WHERE seq = ?1",
                params![q.seq, run],
            )?;
        }
    }
    Ok(())
}

/// What a failed run's wake-up reads about the person, as things stand when its turn begins.
pub(crate) fn person_line(conn: &Connection, project: &str, run: &str) -> Result<&'static str> {
    let work = work_of(conn, run)?;
    Ok(match with_person(conn, project, Some(&work))? {
        Same::No => "The person has no open question about this work.",
        Same::Yes | Same::Unclear => {
            "The person has an open question or a card in this project: do not start or resume anything before they answer. If they were not asked about this run yet, ask them with chat.ask how to go on with it, then end your turn."
        }
    })
}

/// The works a wake-up reads about now, as `(project, first run)`.
pub(crate) type Works = Mutex<HashSet<(String, String)>>;

/// The one wake-up that reads about a work. However its turn ends (a panic too), the work is
/// free again and the failures that waited for it get their turn.
pub(crate) struct Reading<'a> {
    service: &'a Workflows,
    work: (String, String),
}

/// What becomes of a failed run's wake-up.
pub(crate) enum Turn<'a> {
    Read(Reading<'a>),
    /// Another wake-up reads about the same work: this one waits, still `recorded`.
    Waits,
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        crate::service::lock(&self.service.wakes_reading).remove(&self.work);
        let (project, work) = &self.work;
        match self.service.read(|c| failures_waiting(c, project, work)) {
            Ok(waiting) => {
                for message_id in waiting {
                    self.service.dispatch_wake(project, &message_id);
                }
            }
            Err(e) => tracing::warn!(error = %e, "could not look for failures that waited"),
        }
    }
}

/// The failures of `work` recorded and not read yet.
fn failures_waiting(conn: &Connection, project: &str, work: &str) -> Result<Vec<String>> {
    let rows = conn
        .prepare(
            "SELECT message_id, json_extract(body, '$.workflow_id') FROM orc_messages
             WHERE project_id = ?1 AND channel = 'trigger' AND kind = 'run.failed'
               AND state = 'recorded' ORDER BY seq",
        )?
        .query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, Option<String>)>>>()?;
    let mut out = Vec::new();
    for (message_id, run) in rows {
        if let Some(run) = run {
            if work_of(conn, &run)? == work {
                out.push(message_id);
            }
        }
    }
    Ok(out)
}

/// Whether a failed run's wake-up needs no turn: the person was already asked about the work,
/// or has a card for it, or it went on meanwhile. Returns why, as a code for the record.
pub(crate) fn joined(conn: &Connection, project: &str, run: &str) -> Result<Option<Value>> {
    if moved_on(conn, run)? {
        return Ok(Some(json!("moved_on")));
    }
    let work = work_of(conn, run)?;
    Ok((with_person(conn, project, Some(&work))? == Same::Yes).then(|| json!("with_person")))
}

impl Workflows {
    /// Takes the reading of the work of `run` for one wake-up.
    pub(crate) fn wake_reads(&self, project: &str, run: &str) -> Result<Turn<'_>> {
        let work = (project.to_owned(), self.read(|c| work_of(c, run))?);
        if !crate::service::lock(&self.wakes_reading).insert(work.clone()) {
            return Ok(Turn::Waits);
        }
        Ok(Turn::Read(Reading {
            service: self,
            work,
        }))
    }
}
