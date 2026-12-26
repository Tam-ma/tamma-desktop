//! The local store of ongoing requirements runs (`workflows.sqlite`, schema 11).
//!
//! `requirements_runs` is what the thread and the ongoing-workflows list read: the run, its
//! workflow and engine, thread and project, stage, what it waits for, the round, the token to
//! continue it with and the last update. It is written on every directive and receipt, so a
//! restart of the app or of tammad resumes the run at the same step.
//!
//! `requirements_data` holds what never leaves this computer: the request, the answers, the
//! clarified requirement and the document. Nothing in it goes into events.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::Value;

use super::{ReqQuestion, ReqWait};
use crate::error::{Result, WorkflowError};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS requirements_runs (
    run_id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    engine TEXT NOT NULL,
    work_workflow_id TEXT,
    remote_run_id TEXT,
    project_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    wire_thread_id TEXT NOT NULL,
    wire_project_id TEXT,
    request_id TEXT,
    origin TEXT NOT NULL,
    status TEXT NOT NULL,
    phase TEXT NOT NULL,
    stage TEXT NOT NULL,
    step_seq INTEGER NOT NULL DEFAULT 0,
    waiting_for TEXT NOT NULL,
    wait TEXT,
    round INTEGER NOT NULL DEFAULT 0,
    max_rounds INTEGER NOT NULL,
    bookmark_token TEXT,
    pending_receipt TEXT,
    pending_choice TEXT,
    choice_at_ms INTEGER,
    choice_command_id TEXT,
    answered_by TEXT,
    answered_on_device_id TEXT,
    outcome_code TEXT,
    next_workflow_id TEXT,
    assumed INTEGER NOT NULL DEFAULT 0,
    cause_unknown INTEGER NOT NULL DEFAULT 0,
    document_sha256 TEXT,
    last_error TEXT,
    started_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS requirements_runs_open ON requirements_runs (status, project_id);
CREATE INDEX IF NOT EXISTS requirements_runs_work ON requirements_runs (work_workflow_id);
CREATE TABLE IF NOT EXISTS requirements_data (
    run_id TEXT PRIMARY KEY REFERENCES requirements_runs (run_id) ON DELETE CASCADE,
    request TEXT NOT NULL,
    is_bug INTEGER NOT NULL DEFAULT 0,
    clarified TEXT,
    seeds TEXT NOT NULL DEFAULT '[]',
    questions TEXT NOT NULL DEFAULT '[]',
    answers TEXT NOT NULL DEFAULT '[]',
    change_request TEXT,
    document TEXT,
    assumption_reason TEXT,
    held_message TEXT
);
";

/// Run lifecycle (`status`).
pub(crate) mod status {
    pub const ACTIVE: &str = "active";
    pub const COMPLETED: &str = "completed";
    pub const ESCALATED: &str = "escalated";
    pub const HALTED: &str = "halted";
    pub const CANCELLED: &str = "cancelled";
}

/// What the driver does next (`phase`).
pub(crate) mod phase {
    /// Start the run with the backend.
    pub const START: &str = "start";
    /// Run the current stage here and send its receipt.
    pub const STEP: &str = "step";
    /// Send the person's choice.
    pub const RESPOND: &str = "respond";
    /// Wait for the person.
    pub const HUMAN: &str = "human";
    pub const DONE: &str = "done";
}

/// One run as the store holds it. `bookmark_token` is never serialized.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequirementsRunRow {
    pub run_id: String,
    pub workflow_id: String,
    pub engine: String,
    pub work_workflow_id: Option<String>,
    pub remote_run_id: Option<String>,
    pub project_id: String,
    pub thread_id: String,
    #[serde(skip)]
    pub wire_thread_id: String,
    #[serde(skip)]
    pub wire_project_id: Option<String>,
    pub request_id: Option<String>,
    pub origin: String,
    pub status: String,
    pub phase: String,
    pub stage: String,
    pub step_seq: u32,
    pub waiting_for: String,
    pub wait: Option<ReqWait>,
    pub round: u32,
    pub max_rounds: u32,
    #[serde(skip)]
    pub bookmark_token: Option<String>,
    #[serde(skip)]
    pub pending_receipt: Option<String>,
    #[serde(skip)]
    pub pending_choice: Option<String>,
    /// When the person's choice was accepted (a replay after a restart uses this time).
    #[serde(skip)]
    pub choice_at_ms: Option<i64>,
    /// The command or chat message that made the choice (a retry of it is a replay).
    #[serde(skip)]
    pub choice_command_id: Option<String>,
    #[serde(skip)]
    pub answered_by: Option<String>,
    /// The computer or phone the answer came from (`dev-…` here, or a paired device's id).
    #[serde(skip)]
    pub answered_on_device_id: Option<String>,
    pub outcome_code: Option<String>,
    pub next_workflow_id: Option<String>,
    pub assumed: bool,
    pub cause_unknown: bool,
    pub document_sha256: Option<String>,
    pub last_error: Option<String>,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
}

const SELECT: &str = "SELECT run_id, workflow_id, engine, work_workflow_id, remote_run_id,
    project_id, thread_id, wire_thread_id, wire_project_id, request_id, origin, status, phase,
    stage, step_seq, waiting_for, wait, round, max_rounds, bookmark_token, pending_receipt,
    pending_choice, answered_by, outcome_code, next_workflow_id, assumed, cause_unknown,
    document_sha256, last_error, started_at_ms, updated_at_ms, choice_at_ms, choice_command_id,
    answered_on_device_id
    FROM requirements_runs";

fn row(r: &Row<'_>) -> rusqlite::Result<RequirementsRunRow> {
    let wait: Option<String> = r.get(16)?;
    Ok(RequirementsRunRow {
        run_id: r.get(0)?,
        workflow_id: r.get(1)?,
        engine: r.get(2)?,
        work_workflow_id: r.get(3)?,
        remote_run_id: r.get(4)?,
        project_id: r.get(5)?,
        thread_id: r.get(6)?,
        wire_thread_id: r.get(7)?,
        wire_project_id: r.get(8)?,
        request_id: r.get(9)?,
        origin: r.get(10)?,
        status: r.get(11)?,
        phase: r.get(12)?,
        stage: r.get(13)?,
        step_seq: r.get(14)?,
        waiting_for: r.get(15)?,
        wait: wait.and_then(|w| serde_json::from_str(&w).ok()),
        round: r.get(17)?,
        max_rounds: r.get(18)?,
        bookmark_token: r.get(19)?,
        pending_receipt: r.get(20)?,
        pending_choice: r.get(21)?,
        answered_by: r.get(22)?,
        outcome_code: r.get(23)?,
        next_workflow_id: r.get(24)?,
        assumed: r.get::<_, i64>(25)? != 0,
        cause_unknown: r.get::<_, i64>(26)? != 0,
        document_sha256: r.get(27)?,
        last_error: r.get(28)?,
        started_at_ms: r.get(29)?,
        updated_at_ms: r.get(30)?,
        choice_at_ms: r.get(31)?,
        choice_command_id: r.get(32)?,
        answered_on_device_id: r.get(33)?,
    })
}

pub(crate) fn load(conn: &Connection, run_id: &str) -> Result<RequirementsRunRow> {
    find(conn, run_id)?.ok_or_else(|| WorkflowError::not_found("No requirements run with that id."))
}

pub(crate) fn find(conn: &Connection, run_id: &str) -> Result<Option<RequirementsRunRow>> {
    Ok(conn
        .query_row(&format!("{SELECT} WHERE run_id = ?1"), [run_id], row)
        .optional()?)
}

pub(crate) fn by_work(conn: &Connection, work_id: &str) -> Result<Option<RequirementsRunRow>> {
    Ok(conn
        .query_row(
            &format!("{SELECT} WHERE work_workflow_id = ?1 ORDER BY started_at_ms DESC LIMIT 1"),
            [work_id],
            row,
        )
        .optional()?)
}

pub(crate) fn by_remote(
    conn: &Connection,
    remote_run_id: &str,
) -> Result<Option<RequirementsRunRow>> {
    Ok(conn
        .query_row(
            &format!("{SELECT} WHERE remote_run_id = ?1 ORDER BY started_at_ms DESC LIMIT 1"),
            [remote_run_id],
            row,
        )
        .optional()?)
}

/// The server confirmed the end of a run cancelled here: its token is no longer needed (a
/// newer token, saved by a step that answered after the cancel, stays).
pub(crate) fn forget_token(conn: &Connection, run_id: &str, token: &str) -> Result<()> {
    conn.execute(
        "UPDATE requirements_runs SET bookmark_token = NULL
         WHERE run_id = ?1 AND bookmark_token = ?2 AND status <> 'active'",
        rusqlite::params![run_id, token],
    )?;
    Ok(())
}

/// Runs cancelled here whose server run is not confirmed ended yet.
pub(crate) fn cancel_pending(conn: &Connection) -> Result<Vec<RequirementsRunRow>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE status = 'cancelled' AND bookmark_token IS NOT NULL
         ORDER BY updated_at_ms LIMIT 50"
    ))?;
    let rows = stmt
        .query_map([], row)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn list(
    conn: &Connection,
    project_id: Option<&str>,
    thread_id: Option<&str>,
    open_only: bool,
    limit: usize,
) -> Result<Vec<RequirementsRunRow>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE (?1 IS NULL OR project_id = ?1)
           AND (?2 IS NULL OR thread_id = ?2)
           AND (?3 = 0 OR status = 'active')
         ORDER BY updated_at_ms DESC, run_id LIMIT ?4"
    ))?;
    let rows = stmt
        .query_map(
            params![
                project_id,
                thread_id,
                i64::from(open_only),
                i64::try_from(limit).unwrap_or(200)
            ],
            row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Ended runs that still hold a chat message the person has not said where to send.
pub(crate) fn ended_with_held(
    conn: &Connection,
    project_id: Option<&str>,
    thread_id: Option<&str>,
    limit: usize,
) -> Result<Vec<RequirementsRunRow>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE (?1 IS NULL OR project_id = ?1)
           AND (?2 IS NULL OR thread_id = ?2)
           AND status <> 'active'
           AND run_id IN (SELECT run_id FROM requirements_data
                          WHERE held_message IS NOT NULL AND held_message <> '[]')
         ORDER BY updated_at_ms DESC, run_id LIMIT ?3"
    ))?;
    let rows = stmt
        .query_map(
            params![project_id, thread_id, i64::try_from(limit).unwrap_or(200)],
            row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// A new run row plus its local data row.
#[derive(Debug)]
pub(crate) struct NewRun<'a> {
    pub run_id: &'a str,
    pub workflow_id: &'a str,
    pub engine: &'a str,
    pub work_workflow_id: Option<&'a str>,
    pub project_id: &'a str,
    pub thread_id: &'a str,
    pub wire_thread_id: &'a str,
    pub wire_project_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub origin: &'a str,
    pub max_rounds: u32,
    pub request: &'a str,
    pub is_bug: bool,
    pub now_ms: i64,
}

pub(crate) fn insert(conn: &Connection, n: &NewRun<'_>) -> Result<()> {
    conn.execute(
        "INSERT INTO requirements_runs (run_id, workflow_id, engine, work_workflow_id, project_id,
            thread_id, wire_thread_id, wire_project_id, request_id, origin, status, phase, stage,
            waiting_for, max_rounds, started_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'active', 'start', 'assess', 'step',
            ?11, ?12, ?12)",
        params![
            n.run_id,
            n.workflow_id,
            n.engine,
            n.work_workflow_id,
            n.project_id,
            n.thread_id,
            n.wire_thread_id,
            n.wire_project_id,
            n.request_id,
            n.origin,
            n.max_rounds,
            n.now_ms
        ],
    )?;
    conn.execute(
        "INSERT INTO requirements_data (run_id, request, is_bug) VALUES (?1, ?2, ?3)",
        params![n.run_id, n.request, i64::from(n.is_bug)],
    )?;
    Ok(())
}

/// The local data of a run (never in events, never sent to the server).
#[derive(Debug, Clone, Default)]
pub(crate) struct LocalData {
    pub request: String,
    pub is_bug: bool,
    pub clarified: Option<String>,
    pub seeds: Vec<String>,
    /// Every question asked, in the local wording.
    pub questions: Vec<ReqQuestion>,
    pub answers: Vec<super::stages::AnswerRound>,
    pub change_request: Option<String>,
    pub document: Option<String>,
    /// Why the document rests on assumptions (`round_cap`, `user_skipped`, `no_new_questions`).
    pub assumption_reason: Option<String>,
    /// A chat message held while the person says whether it answers the questions.
    pub held_message: Option<Value>,
    /// Who asked for `change_request`: `person` or Tamma's side (`orchestrator`, …); `None`
    /// (not kept) is not known to be the person's.
    pub change_by: Option<String>,
    /// Tamma's assumptions, with who made each (see [`super::assumed`]).
    pub assumed: Vec<super::assumed::Assumed>,
}

/// Where who asked for a run's current change is kept.
const CHANGE_BY_SCOPE: &str = "requirements.change_by";
/// Where the closed code of a run's last call failure is kept (no schema migration).
const LAST_ERROR_CODE_SCOPE: &str = "requirements.last_error_code";
/// Whether the thread already received the waiting-for-update note since the last advance.
const UPDATE_WAIT_NOTED_SCOPE: &str = "requirements.update_wait_noted";
/// Monotonic continuation counter when an ended remote run is started again on the same row.
const RESTART_SEQ_SCOPE: &str = "requirements.restart_seq";

pub(crate) fn last_error_code(conn: &Connection, run_id: &str) -> Result<Option<String>> {
    Ok(crate::inputs::kept(conn, LAST_ERROR_CODE_SCOPE, run_id)?
        .and_then(|v| v.as_str().map(str::to_owned)))
}

pub(crate) fn set_last_error_code(
    conn: &Connection,
    run_id: &str,
    code: Option<&str>,
) -> Result<()> {
    match code {
        Some(c) => crate::inputs::keep(conn, LAST_ERROR_CODE_SCOPE, run_id, &Value::from(c)),
        None => crate::inputs::forget(conn, LAST_ERROR_CODE_SCOPE, run_id),
    }
}

pub(crate) fn update_wait_noted(conn: &Connection, run_id: &str) -> Result<bool> {
    Ok(crate::inputs::kept(conn, UPDATE_WAIT_NOTED_SCOPE, run_id)?
        .and_then(|v| v.as_bool())
        .unwrap_or(false))
}

pub(crate) fn set_update_wait_noted(conn: &Connection, run_id: &str, noted: bool) -> Result<()> {
    if noted {
        crate::inputs::keep(conn, UPDATE_WAIT_NOTED_SCOPE, run_id, &Value::Bool(true))
    } else {
        crate::inputs::forget(conn, UPDATE_WAIT_NOTED_SCOPE, run_id)
    }
}

pub(crate) fn restart_seq(conn: &Connection, run_id: &str) -> Result<u32> {
    Ok(crate::inputs::kept(conn, RESTART_SEQ_SCOPE, run_id)?
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0))
}

pub(crate) fn bump_restart_seq(conn: &Connection, run_id: &str) -> Result<u32> {
    let next = restart_seq(conn, run_id)?.saturating_add(1);
    crate::inputs::keep(conn, RESTART_SEQ_SCOPE, run_id, &Value::from(next))?;
    Ok(next)
}

/// Whether `row` is active and waiting for this app to be updated before retrying its server call.
pub(crate) fn is_row_update_waiting(conn: &Connection, row: &RequirementsRunRow) -> Result<bool> {
    if row.status != status::ACTIVE || row.last_error.is_none() {
        return Ok(false);
    }
    Ok(crate::inputs::is_update_required_code(
        last_error_code(conn, &row.run_id)?.as_deref(),
    ))
}

/// How long after an earlier run stopped a follow-up in the same thread still inherits it.
pub(crate) const FOLLOW_UP_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// The run just before this one in the same thread and project, when it has not been approved
/// yet (active, escalated, or halted): a follow-up request keeps what it settled. Only that run
/// counts (a completed or cancelled run in between ends the chain), and only when it came from
/// the same origin, was started by the same person, and was last updated within
/// [`FOLLOW_UP_WINDOW_MS`] of this run's start.
pub(crate) fn earlier_in_thread(
    conn: &Connection,
    row: &RequirementsRunRow,
) -> Result<Option<String>> {
    let started_by = |work: Option<&str>| -> Result<Option<String>> {
        let Some(work) = work else {
            return Ok(None);
        };
        Ok(conn
            .query_row(
                "SELECT json_extract(params, '$.started_by') FROM workflows WHERE workflow_id = ?1",
                [work],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    };
    let Some(mine) = started_by(row.work_workflow_id.as_deref())? else {
        return Ok(None);
    };
    let previous: Option<(String, String, String, Option<String>, i64)> = conn
        .query_row(
            "SELECT run_id, status, origin, work_workflow_id, updated_at_ms FROM requirements_runs
             WHERE project_id = ?2
               AND (thread_id = ?1 OR (thread_id LIKE 'wf-%' AND ?1 LIKE 'wf-%'))
               AND run_id != ?3
               AND started_at_ms <= ?4
             ORDER BY started_at_ms DESC, run_id DESC LIMIT 1",
            params![row.thread_id, row.project_id, row.run_id, row.started_at_ms],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((run_id, status, origin, work, stopped_at)) = previous else {
        return Ok(None);
    };
    let follows = matches!(status.as_str(), "active" | "escalated" | "halted")
        && origin == row.origin
        && row.started_at_ms.saturating_sub(stopped_at) <= FOLLOW_UP_WINDOW_MS
        && started_by(work.as_deref())?.as_deref() == Some(mine.as_str());
    Ok(follows.then_some(run_id))
}

/// A requirements run's trouble with its current step (schema 19), kept across restarts and
/// resumes so a step that keeps failing ends: replies in a row that did not succeed, the
/// failed ones among them, pauses in a row, and until when the step is paused (`i64::MAX`:
/// until the person continues).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StageTrouble {
    pub in_a_row: u32,
    pub failed: u32,
    pub pauses: u32,
    pub paused_until_ms: Option<i64>,
}

impl StageTrouble {
    /// Whether the step is paused at `now_ms`.
    pub(crate) fn paused_at(&self, now_ms: i64) -> bool {
        self.paused_until_ms.is_some_and(|until| now_ms < until)
    }
}

pub(crate) fn trouble(conn: &Connection, run_id: &str) -> Result<StageTrouble> {
    Ok(conn
        .query_row(
            "SELECT trouble_in_a_row, failed_in_a_row, pauses_in_a_row, paused_until_ms
             FROM requirements_runs WHERE run_id = ?1",
            [run_id],
            |r| {
                Ok(StageTrouble {
                    in_a_row: r.get(0)?,
                    failed: r.get(1)?,
                    pauses: r.get(2)?,
                    paused_until_ms: r.get(3)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

pub(crate) fn set_trouble(conn: &Connection, run_id: &str, t: &StageTrouble) -> Result<()> {
    conn.execute(
        "UPDATE requirements_runs SET trouble_in_a_row = ?2, failed_in_a_row = ?3,
            pauses_in_a_row = ?4, paused_until_ms = ?5 WHERE run_id = ?1",
        params![run_id, t.in_a_row, t.failed, t.pauses, t.paused_until_ms],
    )?;
    Ok(())
}

/// Clears the stage trouble of the active requirements runs of work run `workflow_id` that
/// Tamma paused or stopped, so their step runs again. One guarded write: a count recorded
/// meanwhile by the driver is never lost to a stale read.
pub(crate) fn release_trouble(conn: &Connection, workflow_id: &str) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE requirements_runs SET trouble_in_a_row = 0, failed_in_a_row = 0,
            pauses_in_a_row = 0, paused_until_ms = NULL
         WHERE work_workflow_id = ?1 AND status = ?2
           AND (paused_until_ms IS NOT NULL OR pauses_in_a_row > 0)",
        params![workflow_id, status::ACTIVE],
    )?)
}

pub(crate) fn data(conn: &Connection, run_id: &str) -> Result<LocalData> {
    let mut d = local_data(conn, run_id)?;
    d.change_by = change_author(crate::inputs::kept_strict(conn, CHANGE_BY_SCOPE, run_id)?);
    d.assumed = super::assumed::read_kept(crate::inputs::kept_strict(
        conn,
        super::assumed::SCOPE,
        run_id,
    )?);
    Ok(d)
}

/// Who asked for the run's change, as kept: `None` when nothing is kept (not known to be the
/// person's). Kept but not a name is an author this build cannot read, never the person.
fn change_author<E>(kept: Option<std::result::Result<Value, E>>) -> Option<String> {
    kept.map(|v| {
        v.ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| super::assumed::UNREADABLE.to_owned())
    })
}

/// The run's row of `requirements_data` (without what [`data`] adds from kept inputs).
fn local_data(conn: &Connection, run_id: &str) -> Result<LocalData> {
    fn parse<T: serde::de::DeserializeOwned + Default>(s: String) -> T {
        serde_json::from_str(&s).unwrap_or_default()
    }
    conn.query_row(
        "SELECT request, is_bug, clarified, seeds, questions, answers, change_request, document,
            held_message, assumption_reason FROM requirements_data WHERE run_id = ?1",
        [run_id],
        |r| {
            Ok(LocalData {
                request: r.get(0)?,
                is_bug: r.get::<_, i64>(1)? != 0,
                clarified: r.get(2)?,
                seeds: parse(r.get(3)?),
                questions: parse(r.get(4)?),
                answers: parse(r.get(5)?),
                change_request: r.get(6)?,
                document: r.get(7)?,
                held_message: r
                    .get::<_, Option<String>>(8)?
                    .and_then(|s| serde_json::from_str(&s).ok()),
                assumption_reason: r.get(9)?,
                change_by: None,
                assumed: Vec::new(),
            })
        },
    )
    .optional()?
    .ok_or_else(|| WorkflowError::not_found("No requirements run with that id."))
}

pub(crate) fn save_data(conn: &Connection, run_id: &str, d: &LocalData) -> Result<()> {
    conn.execute(
        "UPDATE requirements_data SET clarified = ?2, seeds = ?3, questions = ?4, answers = ?5,
            change_request = ?6, document = ?7, held_message = ?8, assumption_reason = ?9
         WHERE run_id = ?1",
        params![
            run_id,
            d.clarified,
            serde_json::to_string(&d.seeds)?,
            serde_json::to_string(&d.questions)?,
            serde_json::to_string(&d.answers)?,
            d.change_request,
            d.document,
            d.held_message.as_ref().map(Value::to_string),
            d.assumption_reason,
        ],
    )?;
    match d
        .change_by
        .as_deref()
        .filter(|_| d.change_request.is_some())
    {
        Some(by) => crate::inputs::keep(conn, CHANGE_BY_SCOPE, run_id, &Value::from(by))?,
        None => crate::inputs::forget(conn, CHANGE_BY_SCOPE, run_id)?,
    }
    if d.assumed.is_empty() {
        crate::inputs::forget(conn, super::assumed::SCOPE, run_id)?;
    } else {
        crate::inputs::keep(
            conn,
            super::assumed::SCOPE,
            run_id,
            &serde_json::to_value(&d.assumed)?,
        )?;
    }
    Ok(())
}

/// Writes every mutable column of `r` (the run's state after one directive or receipt).
pub(crate) fn save(conn: &Connection, r: &RequirementsRunRow) -> Result<()> {
    conn.execute(
        "UPDATE requirements_runs SET remote_run_id = ?2, status = ?3, phase = ?4, stage = ?5,
            step_seq = ?6, waiting_for = ?7, wait = ?8, round = ?9, bookmark_token = ?10,
            pending_receipt = ?11, pending_choice = ?12, answered_by = ?13, outcome_code = ?14,
            next_workflow_id = ?15, assumed = ?16, cause_unknown = ?17, document_sha256 = ?18,
            last_error = ?19, updated_at_ms = ?20, choice_at_ms = ?21, choice_command_id = ?22,
            answered_on_device_id = ?23, engine = ?24
         WHERE run_id = ?1",
        params![
            r.run_id,
            r.remote_run_id,
            r.status,
            r.phase,
            r.stage,
            r.step_seq,
            r.waiting_for,
            r.wait.as_ref().map(serde_json::to_string).transpose()?,
            r.round,
            r.bookmark_token,
            r.pending_receipt,
            r.pending_choice,
            r.answered_by,
            r.outcome_code,
            r.next_workflow_id,
            i64::from(r.assumed),
            i64::from(r.cause_unknown),
            r.document_sha256,
            r.last_error,
            r.updated_at_ms,
            r.choice_at_ms,
            r.choice_command_id,
            r.answered_on_device_id,
            r.engine,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_change_author_that_is_not_a_name_is_never_the_person() {
        assert_eq!(change_author::<()>(None), None);
        assert_eq!(
            change_author::<()>(Some(Ok(json!("orchestrator")))).as_deref(),
            Some("orchestrator")
        );
        for unreadable in [json!(42), json!(null), json!({"by": "person"})] {
            assert_eq!(
                change_author::<()>(Some(Ok(unreadable))).as_deref(),
                Some(super::super::assumed::UNREADABLE)
            );
        }
        // Kept text that is not JSON at all.
        assert_eq!(
            change_author(Some(serde_json::from_str::<Value>("not json"))).as_deref(),
            Some(super::super::assumed::UNREADABLE)
        );
    }
}
