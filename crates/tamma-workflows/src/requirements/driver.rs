//! The requirements driver: opens the gate in front of a work run, drives the requirements run
//! through its backend, records every directive and receipt in the local store, takes the
//! person's answers, routes chat while a thread waits, cancels, and resumes after a restart.
//!
//! A work run started with `requirements` is created `waiting` with
//! `params.requirements.state = "gathering"`; nothing of it runs until the requirements run
//! completes. Then the gate opens (`state = "accepted"`) and planning reads the approved
//! document. An escalated, halted or cancelled requirements run cancels the work run.

use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::policy::{self, APPROVE, ASK, ASSESS, INCORPORATE, WRITE};
use super::routing::{route_chat, ChatRoute, ChatTarget};
use super::stages::{self, clip, Answer, AnswerRound, RequirementsTurn, StageInputs};
use super::store::{self, phase, status, NewRun, RequirementsRunRow};
use super::{
    Advance, LocalBackend, ReqDecision, ReqQuestion, ReqReceipt, RequirementsBackend, RunContext,
    Verdict,
};
use crate::docs::parse;
use crate::documents::DocumentTypeKey;
use crate::engine::{load_workflow, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::orc::queue::Written;
use crate::service::{lock, new_id, receipt_lookup, receipt_store, Workflows};

/// Requirements runs' ids start with this (the host's kicker drives them like workflows).
pub(crate) const RUN_PREFIX: &str = "req-";
/// The question shown for a chat message that may be a new request.
pub const ROUTE_QUESTION: &str = "Answer to the open questions, or a new request?";
/// Where a held chat message can go (`requirements.route`). Desktop's shell checks the same
/// list (`tests/shell_contract.rs` keeps the two equal).
pub const ROUTES: &[&str] = &["answer", "new_request", "dismiss"];
/// The question for a held message that could reply to Tamma's own chat question.
pub const ROUTE_QUESTION_TAMMA: &str =
    "Is this your reply to Tamma, or an answer to the requirements questions?";
/// The reply to a generic yes ("looks good", "ok") at the approval: what Tamma understood, and
/// how to approve (the card stays with the person).
const NOT_EXACT_IN_THREAD: &str = "I read that as a yes, but nothing is approved yet. To approve the requirements, reply with the single word \"approve\" or press Approve on the card.";
/// [`NOT_EXACT_IN_THREAD`] for a reply written in Arabic.
const NOT_EXACT_IN_THREAD_AR: &str = "فهمت أنك توافق، لكن لم تتم الموافقة بعد. للموافقة على المتطلبات ردّ بكلمة واحدة: «موافق»، أو اضغط زر الموافقة على البطاقة.";
/// The reply to an approval word that is not the person's first reply to the document: Tamma
/// asked or was asked something else since, so the approval is taken from the card only.
const NOT_FIRST_IN_THREAD: &str = "Nothing is approved yet: more was said in this chat after the requirements were posted, so please press Approve on the card to approve them.";
/// [`NOT_FIRST_IN_THREAD`] for a reply written in Arabic.
const NOT_FIRST_IN_THREAD_AR: &str = "لم تتم الموافقة بعد: قيل في هذه المحادثة شيء آخر بعد نشر المتطلبات، لذلك اضغط زر الموافقة على البطاقة للموافقة عليها.";
/// The reply to an approval word for requirements this chat never showed (the run does not
/// post to it, or the word came first): the approval is taken from the card only.
const NOT_SHOWN_IN_THREAD: &str = "Nothing is approved yet: these requirements were not posted in this chat before your reply, so please press Approve on the card to approve them.";
/// [`NOT_SHOWN_IN_THREAD`] for a reply written in Arabic.
const NOT_SHOWN_IN_THREAD_AR: &str = "لم تتم الموافقة بعد: لم تُنشر هذه المتطلبات في هذه المحادثة قبل ردك، لذلك اضغط زر الموافقة على البطاقة للموافقة عليها.";
/// The reply to an approval word that cannot approve the requirements as they are now for
/// any other reason (another version, another open decision, a message already used, no
/// document): the approval is taken from the card only.
const NOT_TAKEN_IN_THREAD: &str = "Nothing is approved yet: a chat reply cannot approve these requirements as they are now, so please press Approve on the card to approve them.";
/// [`NOT_TAKEN_IN_THREAD`] for a reply written in Arabic.
const NOT_TAKEN_IN_THREAD_AR: &str = "لم تتم الموافقة بعد: لا يمكن لرد في المحادثة الموافقة على هذه المتطلبات بصيغتها الحالية، لذلك اضغط زر الموافقة على البطاقة للموافقة عليها.";
/// Longest answer, note or change kept (characters).
const MAX_ANSWER_CHARS: usize = 8_000;

/// How work requests gather requirements (Tamma-owned runtime config, never repository files).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequirementsConfig {
    /// Chat, issue and connector work starts go through the requirements stage.
    pub gate_work: bool,
    /// Question rounds before the document is written on stated assumptions.
    pub max_rounds: u32,
    /// How long a question waits for the person (seconds; the local engine).
    pub wait_secs: u64,
}

impl Default for RequirementsConfig {
    fn default() -> Self {
        RequirementsConfig {
            gate_work: true,
            max_rounds: policy::DEFAULT_MAX_ROUNDS,
            wait_secs: policy::DEFAULT_WAIT_SECS,
        }
    }
}

/// Where a work request came from (`run_context.origin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementsOrigin {
    Chat,
    Issue,
    Connector,
}

impl RequirementsOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            RequirementsOrigin::Chat => "chat",
            RequirementsOrigin::Issue => "issue",
            RequirementsOrigin::Connector => "connector",
        }
    }
}

/// `workflow.start`'s `requirements`: gather requirements before the run plans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequirementsGate {
    pub origin: RequirementsOrigin,
    /// The chat message, issue or connector item behind the request (kept local; only a
    /// salted hash of it is sent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The thread the questions are asked in (default: the flow's own sub-thread, or its
    /// parent flow's sub-thread when nested, keeping `orc:<project>` free).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// The project's main Orchestrator chat thread (`orc:<project>`).
pub(crate) fn project_thread(project_id: &str) -> String {
    format!("orc:{project_id}")
}

/// Whether `row` narrates into the project's chat stream (the project thread itself, or
/// a flow sub-thread owned by a workflow in this project).
fn narrates_to_project(row: &RequirementsRunRow) -> bool {
    row.thread_id == project_thread(&row.project_id)
        || row.work_workflow_id.as_deref() == Some(row.thread_id.as_str())
        || row.thread_id.starts_with("wf-")
}

/// A salted, one-way id for the server: the same local id always maps to the same wire id,
/// and the wire id says nothing about the local one (`t-…`, `p-…`, `r-…`).
pub(crate) fn wire_id(salt: &str, kind: &str, value: &str) -> String {
    let digest = stages::sha256_hex(format!("{salt}\n{kind}\n{value}").as_bytes());
    format!("{kind}-{}", &digest[..32])
}

pub(crate) fn salt(conn: &Connection) -> Result<String> {
    const KEY: &str = "requirements.salt";
    let read = |c: &Connection| -> Result<Option<String>> {
        Ok(
            c.query_row("SELECT value FROM meta WHERE key = ?1", [KEY], |r| r.get(0))
                .optional()?,
        )
    };
    if let Some(s) = read(conn)? {
        return Ok(s);
    }
    let fresh = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    conn.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
        params![KEY, fresh],
    )?;
    // The insert stored `fresh` or kept another writer's row; nothing deletes this key.
    Ok(conn.query_row("SELECT value FROM meta WHERE key = ?1", [KEY], |r| r.get(0))?)
}

/// What a finished requirements run does to its work run (after the transaction).
#[derive(Debug)]
enum WorkAfter {
    Nothing,
    Release(String),
    Cancel(String, &'static str),
    /// A run cancelled here while its start was in flight: end it on the server too
    /// (`engine`, `token`).
    /// End the server's run of a run cancelled here: (run id, engine, the newest token).
    CancelRemote(String, String, String),
}

/// One answer to a wait (see [`Workflows::requirements_answer`]).
#[derive(Debug)]
/// Who wrote a chat message: whether it is the person, and the device they wrote it on.
pub(crate) struct ChatAuthor {
    pub person: bool,
    pub device: Option<String>,
}

struct AnswerInput<'a> {
    choice: &'a str,
    answers: Vec<Answer>,
    note: Option<String>,
    change: Option<String>,
    by: &'a str,
    /// The computer or phone the answer came from.
    on_device: Option<String>,
    command_id: Option<&'a str>,
    /// Person chat message id when the Orchestrator forwards the person's own chat reply
    /// (`workflow.answer` with `person_message_id`); verified atomically inside the transaction.
    person_message_id: Option<&'a str>,
    held: Option<&'a str>,
    receipt: Option<(&'static str, &'a Value)>,
    /// An approval only automation may give is checked against the person's policy in the
    /// answer's own transaction (the Orchestrator's, see `crate::orc::asks`).
    automated_only: bool,
    /// The choices the Orchestrator names as its own (`workflow.answer`'s `assumptions`): kept
    /// as Tamma's, whoever's words the answers are.
    assumptions: Vec<super::assumed::Entry>,
}

/// `requirements.respond`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RespondParams {
    run_id: String,
    wait_id: String,
    choice: String,
    #[serde(default)]
    answers: Vec<Answer>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    change: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunRef {
    run_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    open_only: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResumeParams {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteParams {
    run_id: String,
    message_id: String,
    /// `answer`, `new_request` or `dismiss`.
    route: String,
}

/// Principals that are never the person: Tamma itself, schedules and agents. They cannot
/// answer a requirements question (an agent never answers its own `await_human`).
pub fn is_agent_principal(principal: &str) -> bool {
    crate::orc::parse_principal(principal).is_some()
        || ["schedule:", "agent:", "requirements", "tamma:"]
            .iter()
            .any(|p| principal.starts_with(p))
}

fn req_stepped_recorded(tx: &Connection, run_id: &str, step_seq: u32) -> Result<bool> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM outbox WHERE event_type = 'REQUIREMENTS.RUN.STEPPED' \
             AND json_extract(payload, '$.runId') = ?1 \
             AND json_extract(payload, '$.stepSeq') = ?2 LIMIT 1",
            rusqlite::params![run_id, step_seq],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn event(
    tx: &Connection,
    event_type: &'static str,
    row: &RequirementsRunRow,
    extra: Value,
) -> Result<()> {
    let mut payload = json!({
        "runId": row.run_id,
        "workflowId": row.workflow_id,
        "engine": row.engine,
        "projectId": row.project_id,
        "threadId": row.thread_id,
        "workId": row.work_workflow_id,
        "origin": row.origin,
        "stage": row.stage,
        "round": row.round,
        "status": row.status,
    });
    if let (Some(p), Some(e)) = (payload.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            p.insert(k.clone(), v.clone());
        }
    }
    ev(event_type, payload)
        .tag("projectId", &row.project_id)
        .tag("runId", &row.run_id)
        .tag(
            "workflowId",
            row.work_workflow_id.as_deref().unwrap_or_default(),
        )
        .emit(tx)
}

/// Failed stages in a streak of replies that did not succeed before the work run pauses
/// ([`STAGE_RETRY_MS`]) and says so.
const MAX_STAGE_FAILURES: u32 = 3;
/// Replies in a row that did not succeed (failed, sent back for revision, blocked) before the
/// same pause: a model that never gives a usable reply must not loop without end.
const MAX_STAGE_TROUBLE: u32 = 8;
/// Pauses in a row before a step that keeps failing stops the run instead.
const MAX_STAGE_PAUSES: u32 = 3;
/// How long a paused requirements step waits before it is tried again by itself.
pub(crate) const STAGE_RETRY_MS: i64 = 5 * 60 * 1000;

/// A Tamma message in the project's thread. Returns its recorded `message_id` when the run
/// narrates into the project's chat stream.
fn thread_note(
    tx: &Connection,
    row: &RequirementsRunRow,
    text: &str,
    now: &str,
) -> Result<Option<String>> {
    thread_note_kind(tx, row, "requirements", text, now)
}

fn update_waiting_note(
    tx: &Connection,
    row: &RequirementsRunRow,
    now: &str,
) -> Result<Option<String>> {
    thread_note_kind(
        tx,
        row,
        "run.update_required_waiting",
        crate::inputs::CLIENT_UPDATE_WAITING_MESSAGE,
        now,
    )
}

fn thread_note_kind(
    tx: &Connection,
    row: &RequirementsRunRow,
    kind: &str,
    text: &str,
    now: &str,
) -> Result<Option<String>> {
    if !narrates_to_project(row) {
        return Ok(None);
    }
    let id = crate::orc::record_message(
        tx,
        &crate::orc::OrcMessage {
            channel: "chat",
            direction: "outbound",
            project_id: &row.project_id,
            kind,
            body: json!({"text": text, "run_id": row.run_id}),
            correlation_id: None,
            causation_id: None,
        },
        now,
    )?;
    ev(
        "ORC.MESSAGE.APPENDED",
        json!({"projectId": row.project_id, "text": text, "author": "orc", "messageId": id,
            "kind": kind, "runId": row.run_id}),
    )
    .tag("projectId", &row.project_id)
    .emit(tx)?;
    Ok(Some(id))
}

/// Whether the server already accepted this run (with a remote run id or token).
fn has_server_run(row: &RequirementsRunRow) -> bool {
    row.remote_run_id.as_deref().is_some_and(|s| !s.is_empty())
        || row.bookmark_token.as_deref().is_some_and(|s| !s.is_empty())
}

/// The digest of run `run_id`'s current document while the run waits for its approval.
pub(crate) fn approval_document_sha256(conn: &Connection, run_id: &str) -> Result<Option<String>> {
    if store::load(conn, run_id)?.stage != APPROVE {
        return Ok(None);
    }
    Ok(current_document_sha256(&store::data(conn, run_id)?))
}

fn current_document_sha256(data: &store::LocalData) -> Option<String> {
    data.document
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(|d| stages::sha256_hex(d.as_bytes()))
}

/// Refusal for routing a held message the person did not write as an answer or a change.
const HELD_NOT_THE_PERSONS: &str =
    "That message is not the person's own, so it cannot answer their questions or change their requirements.";

/// Why an answer with words the person did not give is refused.
const NOT_THE_PERSONS_ANSWER: &str = "`answers` carry only the person's own words, passed on with person_message_id. Give your own choices in `assumptions` ({about, chose, keeps_existing, why}, with ask_id set to the question id): Tamma shows them as its assumptions, never as the person's answers.";

/// What the Orchestrator's `workflow.answer` gives a requirements wait.
struct OrcAnswer {
    answers: Vec<Answer>,
    note: Option<String>,
    change: Option<String>,
    assumptions: Vec<super::assumed::Entry>,
}

fn parse_orc_req_answer_fields(
    choice: &str,
    args: &Value,
    note: Option<String>,
) -> Result<OrcAnswer> {
    let answers: Vec<Answer> = args["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            // Empty once normalised (only spaces or control characters) is no answer.
            let answer = clip(a["answer"].as_str()?, MAX_ANSWER_CHARS);
            Some(Answer {
                question_id: a["question_id"].as_str()?.to_owned(),
                answer,
            })
            .filter(|a| !a.answer.is_empty())
        })
        .collect();
    let note = note
        .map(|n| clip(&n, MAX_ANSWER_CHARS))
        .filter(|n| !n.is_empty());
    let change = (choice == policy::CHOICE_CHANGE)
        .then(|| note.clone())
        .flatten();
    let note = (choice != policy::CHOICE_CHANGE).then_some(note).flatten();
    Ok(OrcAnswer {
        answers,
        note,
        change,
        assumptions: super::assumed::parse(&args["assumptions"])?,
    })
}

/// Whether chat message `u` is the person's and reached a Tamma turn: the turn's reply (or its
/// unavailable notice) names it as its cause. A held message, one taken as an answer by a
/// requirements run, and a message not from the person (marked so when recorded) did not.
const PERSON_REACHED_TAMMA: &str = "json_extract(u.body, '$.person') = 1
     AND EXISTS(SELECT 1 FROM orc_messages r
     WHERE r.causation_id = u.message_id AND r.kind IN ('orc', 'orc.unavailable'))";

/// Whether a question Tamma asked with `chat.ask` in the project chat is still open: no later
/// person message reached a Tamma turn. `message_id` (the one being routed) does not count.
/// A message that waited in the chat queue replies only to questions asked before it was
/// written: `written` for the one being routed, `seen_seq` for those recorded.
fn tamma_question_open(
    conn: &Connection,
    project: &str,
    message_id: &str,
    written: Option<&Written>,
) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM orc_messages q
             WHERE q.project_id = ?1 AND q.channel = 'chat' AND q.kind = 'orc'
               AND json_extract(q.body, '$.asks') = 1 AND q.seq <= ?3
               AND NOT EXISTS(SELECT 1 FROM orc_messages u
                   WHERE u.project_id = ?1 AND u.channel = 'chat' AND u.kind = 'user'
                     AND u.seq > q.seq AND u.message_id <> ?2
                     AND COALESCE(json_extract(u.body, '$.seen_seq'), u.seq) >= q.seq
                     AND {PERSON_REACHED_TAMMA}))"
        ),
        params![
            project,
            message_id,
            written.map_or(i64::MAX, |w| w.seen_seq)
        ],
        |r| r.get(0),
    )?)
}

/// Whether a person message written after `message_id` reached a Tamma turn (then Tamma's
/// question that `message_id` might have answered is answered).
fn tamma_replied_after(conn: &Connection, project: &str, message_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM orc_messages u
             WHERE u.project_id = ?1 AND u.channel = 'chat' AND u.kind = 'user'
               AND u.seq > (SELECT seq FROM orc_messages WHERE message_id = ?2)
               AND {PERSON_REACHED_TAMMA})"
        ),
        params![project, message_id],
        |r| r.get(0),
    )?)
}

/// Holds chat message `message_id` on run `run_id` until the person says where it goes.
fn hold_message(
    tx: &Connection,
    run_id: &str,
    message_id: &str,
    text: &str,
    person: bool,
    tamma_asked: bool,
) -> Result<()> {
    let mut data = store::data(tx, run_id)?;
    let mut held = match data.held_message.take() {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    // Held as it is served (the card, `requirements.route`): normalised like every kept text.
    held.push(
        json!({"message_id": message_id, "text": clip(text, MAX_ANSWER_CHARS), "person": person,
        "tamma_asked": tamma_asked}),
    );
    data.held_message = Some(Value::Array(held));
    store::save_data(tx, run_id, &data)
}

/// What happens to a chat message that stays with the requirements run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// The run takes it (an answer, approval or change), or it is held as "answer or request?".
    Run(ChatRoute),
    /// Held: the person says whether it replies to Tamma or answers the run's questions.
    Which,
    /// An approval word the thread cannot take ([`not_first`], and why): nothing is approved,
    /// and the card stays.
    NotTaken(NotTaken),
}

/// Why the thread did not take an approval word: each has its own reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotTaken {
    /// More was said in the chat after the requirements were shown.
    NotFirst,
    /// The chat never showed them, or the word came before they were.
    NotShown,
    /// Any other refusal: another version, another open decision, a message already used, no
    /// open wait or no document.
    Other,
}

impl NotTaken {
    /// The thread's route and `reply_kind` for it: a closed code, never text. None of them is a
    /// reply on how to answer the approval ([`crate::orc::asks::HOW_TO_ANSWER`]).
    fn code(self) -> &'static str {
        match self {
            NotTaken::NotFirst => "not_first",
            NotTaken::NotShown => "not_shown",
            NotTaken::Other => "not_taken",
        }
    }

    /// The reply, in the language of the person's `text`.
    fn reply(self, text: &str) -> &'static str {
        let arabic = crate::orc::asks::reads_arabic(text);
        match (self, arabic) {
            (NotTaken::NotFirst, false) => NOT_FIRST_IN_THREAD,
            (NotTaken::NotFirst, true) => NOT_FIRST_IN_THREAD_AR,
            (NotTaken::NotShown, false) => NOT_SHOWN_IN_THREAD,
            (NotTaken::NotShown, true) => NOT_SHOWN_IN_THREAD_AR,
            (NotTaken::Other, false) => NOT_TAKEN_IN_THREAD,
            (NotTaken::Other, true) => NOT_TAKEN_IN_THREAD_AR,
        }
    }
}

/// Whether the person's approval word `message_id` in the requirements thread may not approve
/// `row`'s open wait: the same gate as a reply the Orchestrator passes on
/// ([`crate::orc::asks::verify_person_reply`]): shown in chat, the person's first reply after
/// it, this wait the only one open when they wrote and now, and the version they saw. It
/// fails closed: a refusal, no open wait, or no document to name the version, leaves the card.
fn not_first(
    tx: &Connection,
    row: &RequirementsRunRow,
    message_id: &str,
) -> Result<Option<NotTaken>> {
    let Some(wait) = row.wait.as_ref() else {
        return Ok(Some(NotTaken::Other));
    };
    // The version check needs the document: without it the word cannot name what it approves.
    let Some(sha) = approval_document_sha256(tx, &row.run_id)? else {
        return Ok(Some(NotTaken::Other));
    };
    match crate::orc::asks::verify_person_reply(
        tx,
        crate::orc::asks::REQUIREMENTS,
        &row.run_id,
        &wait.wait_id,
        &row.project_id,
        message_id,
        crate::orc::asks::PersonReplyIntent::RequirementsApprove,
        Some(sha.as_str()),
    ) {
        Ok(_) => Ok(None),
        Err(e) if e.code == tamma_core::ErrorCode::InvalidParams => {
            let code = e.data.as_ref().and_then(|d| d["code"].as_str());
            Ok(Some(match code {
                Some(crate::orc::asks::REPLY_NOT_FIRST) => NotTaken::NotFirst,
                Some(crate::orc::asks::REPLY_NOT_SHOWN) => NotTaken::NotShown,
                _ => NotTaken::Other,
            }))
        }
        Err(e) => Err(e),
    }
}

/// "No held message with that id": already routed, dismissed, or never held. The code lets
/// Desktop say "already handled" in the person's language.
fn held_gone() -> WorkflowError {
    WorkflowError::not_found("No held message with that id.")
        .with_data(json!({"code": "WORKFLOW.HELD_MESSAGE_GONE"}))
}

/// A wait held for the Orchestrator reaches the person: its card shows and the thread says
/// so. Returns `false` when the run no longer waits there.
pub(crate) fn release_held(
    tx: &Connection,
    run_id: &str,
    wait_id: &str,
    note: &str,
    now: &str,
) -> Result<bool> {
    let Some(row) = store::find(tx, run_id)? else {
        return Ok(false);
    };
    let Some(wait) = row.wait.as_ref().filter(|w| {
        w.wait_id == wait_id && row.status == status::ACTIVE && row.phase == phase::HUMAN
    }) else {
        return Ok(false);
    };
    crate::inputs::keep(tx, PERSON_ONLY_WAIT_SCOPE, run_id, &json!(wait.wait_id))?;
    event(
        tx,
        "REQUIREMENTS.RUN.WAITING",
        &row,
        json!({"waitId": wait.wait_id, "kind": wait.kind, "questions": wait.questions.len(),
               "automated": false, "askedBy": crate::orc::asks::BY}),
    )?;
    let chat_note = if row.stage == APPROVE {
        note.to_owned()
    } else {
        crate::orc::asks::format_wait_chat_note(note, wait, true)
    };
    let shown_msg_id = thread_note(tx, &row, &chat_note, now)?;
    if let Some(mid) = shown_msg_id.as_deref() {
        let doc_sha = (row.stage == APPROVE)
            .then(|| {
                store::data(tx, run_id)
                    .ok()
                    .and_then(|d| current_document_sha256(&d))
            })
            .flatten();
        crate::orc::asks::record_wait_shown(
            tx,
            crate::orc::asks::REQUIREMENTS,
            run_id,
            &wait.wait_id,
            &row.project_id,
            mid,
            doc_sha.as_deref(),
        )?;
    }
    crate::engine::set_stage_waiting_on_person(
        tx,
        row.work_workflow_id.as_deref(),
        true,
        "requirements",
    )?;
    Ok(true)
}

/// Whether the run's current wait is held for the Orchestrator ([`crate::orc::asks`]).
fn held_wait(conn: &Connection, row: &RequirementsRunRow) -> Result<bool> {
    match row.wait.as_ref() {
        Some(w) => crate::orc::asks::held(
            conn,
            crate::orc::asks::REQUIREMENTS,
            &row.run_id,
            &w.wait_id,
        ),
        None => Ok(false),
    }
}

/// Whether the wait `row` is at was the person's to answer when they wrote (`written`).
fn saw_wait(written: &Written, row: &RequirementsRunRow) -> bool {
    use crate::orc::asks::{wait_key, REQUIREMENTS};
    row.wait.as_ref().is_some_and(|w| {
        written
            .waits
            .contains(&wait_key(REQUIREMENTS, &row.run_id, &w.wait_id))
    })
}

/// The view of a run the Desktop list and thread show.
fn view(conn: &Connection, row: &RequirementsRunRow) -> Result<Value> {
    let mut v = serde_json::to_value(row)?;
    let human = row.phase == phase::HUMAN && row.waiting_for == "human";
    let held = human && held_wait(conn, row)?;
    v["stage_label"] = json!(if row.status == status::ACTIVE {
        policy::stage_label(&row.stage, human && !held)
    } else {
        match row.status.as_str() {
            status::COMPLETED => "Requirements approved",
            status::ESCALATED => "Needs a person",
            status::CANCELLED => "Cancelled",
            _ => "Stopped",
        }
    });
    // A wait held for the Orchestrator is not the person's yet (see `crate::orc::asks`).
    v["waiting_for_you"] = json!(row.status == status::ACTIVE && human && !held);
    if held {
        v["held_for"] = json!(crate::orc::asks::BY);
    }
    v["held_count"] = json!(store::data(conn, &row.run_id)
        .ok()
        .and_then(|d| d.held_message)
        .and_then(|m| m.as_array().map(Vec::len))
        .unwrap_or(0));
    v["name"] = json!("Gathering requirements");
    if row.last_error.is_some() {
        if let Ok(Some(code)) = store::last_error_code(conn, &row.run_id) {
            v["last_error_code"] = json!(code);
        }
    }
    if let Some(work) = row.work_workflow_id.as_deref() {
        if let Ok(wf) = load_workflow(conn, work) {
            v["work_definition_id"] = json!(wf.definition_id);
            v["work_status"] = json!(wf.status);
            v["title"] = wf.params["title"].clone();
        }
    }
    Ok(v)
}

/// Why an approval wait must stay with the person rather than being approved automatically
/// or by the orchestrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApprovalBlock {
    /// A message routed as an answer while writing may be missing from the document.
    Unwritten,
    /// The document states assumptions or leaves points open (unless the person chose to
    /// skip questions or settled them in chat).
    AssumptionsOrOpenPoints,
    /// The wait names no action key, so only the person can approve it.
    NoActionKey,
}

/// Whether the document rests on assumptions (from local state, Brain's wait flag, or the
/// document text) or leaves points open that only the person can settle.
fn approval_on_assumptions(
    conn: &Connection,
    row: &RequirementsRunRow,
    data: &store::LocalData,
    wait: &super::ReqWait,
) -> bool {
    let assumed = row.assumed || wait.assumed;
    let reason = data
        .assumption_reason
        .as_deref()
        .or(wait.assumption_reason.as_deref());
    let assumes = assumed
        || data
            .document
            .as_deref()
            .is_some_and(stages::states_assumptions);
    (assumes && !stages::decides_open_points(reason))
        || data
            .document
            .as_deref()
            .is_some_and(|d| !stages::open_points(d).is_empty())
        // An assumption of Tamma's that may change what the system does today: the person
        // approves, whatever the dial and however the questions were settled.
        || super::assumed::hold_for_person(
            &data.assumed,
            data.document.as_deref().is_some_and(stages::states_assumptions),
        )
        // A change asked for at approval that is not known to be the person's (Tamma's, or
        // one kept before changes named their author) may change what the system does today;
        // a list that cannot be read is not known either.
        || changes(conn, &row.run_id).map_or(true, |all| all.iter().any(|c| !c.by_person()))
}

/// Shared safety check used by both automated approval and orchestrator approval
/// (`workflow.answer` with `choice == "approve"`): unwritten late messages, assumptions or
/// open points, and the wait's action key. Returns `Ok(action_key)` when safe to check the
/// automation level against `action_key`, or `Err(ApprovalBlock)` when only the person may
/// approve.
fn approval_safety_check<'a>(
    conn: &Connection,
    row: &RequirementsRunRow,
    data: &store::LocalData,
    wait: &'a super::ReqWait,
) -> std::result::Result<&'a str, ApprovalBlock> {
    if data.answers.iter().any(|r| r.unwritten) {
        return Err(ApprovalBlock::Unwritten);
    }
    if approval_on_assumptions(conn, row, data, wait) {
        return Err(ApprovalBlock::AssumptionsOrOpenPoints);
    }
    wait.action_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .ok_or(ApprovalBlock::NoActionKey)
}

/// Ordering key for comparing which of two resolved action thresholds is stricter:
/// disabled/unknown beats enabled, `always_escalate` beats non-escalating, and a higher
/// `min_autonomy` beats a lower one.
fn threshold_strictness(t: &crate::governance::ResolvedThreshold) -> (bool, bool, u8) {
    (!t.enabled, t.always_escalate, t.min_autonomy)
}

fn same_action_key(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let matrix = tamma_decide::matrix::shipped_matrix();
    matrix.canonical_action_id(a).is_some()
        && matrix.canonical_action_id(a) == matrix.canonical_action_id(b)
}

fn is_automated_threshold(t: &crate::governance::ResolvedThreshold) -> bool {
    !t.always_escalate && t.decision == crate::governance::Decision::Automated && t.automated
}

/// Evaluates whether a requirements approval wait may be approved automatically or by the
/// orchestrator. Applies [`approval_safety_check`] and enforces `doc.accept.acceptance_criteria`
/// as the minimum level: if Brain names a different action key, the stricter of the two levels
/// applies and a warning event (`REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH`) is recorded.
fn evaluate_approval_policy(
    tx: &Connection,
    row: &RequirementsRunRow,
    data: &store::LocalData,
    wait: &super::ReqWait,
) -> Result<std::result::Result<crate::governance::ResolvedThreshold, ApprovalBlock>> {
    evaluate_approval_policy_with_warn(tx, row, data, wait, true)
}

fn evaluate_approval_policy_with_warn(
    tx: &Connection,
    row: &RequirementsRunRow,
    data: &store::LocalData,
    wait: &super::ReqWait,
    emit_mismatch: bool,
) -> Result<std::result::Result<crate::governance::ResolvedThreshold, ApprovalBlock>> {
    let key = match approval_safety_check(tx, row, data, wait) {
        Ok(k) => k,
        Err(block) => return Ok(Err(block)),
    };
    let base = crate::policy::decide(tx, policy::APPROVE_ACTION_KEY)?;
    let canonical = tamma_decide::matrix::shipped_matrix().canonical_action_id(key);
    if canonical == Some(policy::APPROVE_ACTION_KEY) {
        return Ok(Ok(base));
    }
    let other = crate::policy::decide(tx, key)?;
    if emit_mismatch {
        tracing::warn!(
            run_id = %row.run_id,
            wait_id = %wait.wait_id,
            action_key = key,
            expected = policy::APPROVE_ACTION_KEY,
            action_min_autonomy = other.min_autonomy,
            expected_min_autonomy = base.min_autonomy,
            "requirements approval wait named an unexpected action key; applying the stricter level"
        );
        event(
            tx,
            "REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH",
            row,
            json!({
                "waitId": wait.wait_id,
                "actionKey": key,
                "expectedActionKey": policy::APPROVE_ACTION_KEY,
                "actionMinAutonomy": other.min_autonomy,
                "expectedMinAutonomy": base.min_autonomy,
            }),
        )?;
    }
    let base_ok = is_automated_threshold(&base);
    let other_ok = is_automated_threshold(&other);
    let stricter = if !other_ok && base_ok {
        other
    } else if !base_ok && other_ok {
        base
    } else if threshold_strictness(&other) > threshold_strictness(&base) {
        other
    } else {
        base
    };
    Ok(Ok(stricter))
}

/// Where why a requirements write was sent back is kept for its next attempt: `{"note", "code",
/// "codes"}`, `codes` every code since the last written document.
const RETRY_SCOPE: &str = "requirements.retry";

/// The codes a kept retry record says the write was sent back for. A record saved before
/// `codes` was kept names only its last `code`.
fn sent_back_codes(record: &Value) -> Vec<String> {
    match record["codes"].as_array() {
        Some(codes) => codes
            .iter()
            .filter_map(|c| c.as_str().map(str::to_owned))
            .collect(),
        None => record["code"]
            .as_str()
            .map(|c| vec![c.to_owned()])
            .unwrap_or_default(),
    }
}
/// The earlier stages the current step reads (`reads_stages`), kept until the next step.
const READS_SCOPE: &str = "requirements.reads_stages";
/// Where every change the person asked for at approval is kept, in order (keyed by the
/// requirements run): the document's own copy is cleared once the writer applies it, but the
/// change stays part of the request, and its asked items.
const CHANGES_SCOPE: &str = "requirements.changes";
/// How many times a run's approval was answered with its late messages (see
/// [`MAX_LATE_CHANGES`]).
const LATE_SCOPE: &str = "requirements.late";
/// An automatic answer staged while `phase == RESPOND` awaits server acceptance. Promoted into
/// `data.answers`, `data.assumed`, and `CHANGES_SCOPE` only when the server accepts the
/// response; discarded if the server hands the wait to the person or refuses `answered_by: auto`.
const PENDING_AUTO_ANSWER_SCOPE: &str = "requirements.pending_auto_answer";
/// Wait id that the server explicitly refused an automatic answer for; kept so recovery never
/// retries an automatic answer on that wait even when all option `orchestrator` flags are false.
const PERSON_ONLY_WAIT_SCOPE: &str = "requirements.person_only_wait";

fn is_person_only_wait(conn: &Connection, run_id: &str, wait_id: &str) -> Result<bool> {
    Ok(crate::inputs::kept(conn, PERSON_ONLY_WAIT_SCOPE, run_id)?
        .and_then(|v| v.as_str().map(|s| s == wait_id))
        .unwrap_or(false))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingAutoAnswer {
    wait_id: String,
    #[serde(default)]
    answer_round: Option<AnswerRound>,
    #[serde(default)]
    assumed: Vec<super::assumed::Assumed>,
    #[serde(default)]
    change_text: Option<String>,
    #[serde(default)]
    change_author: Option<String>,
    #[serde(default)]
    person_words: Option<String>,
    /// Staged automatic late-message rewrite (`late_answer`): only clears `unwritten`, bumps
    /// `LATE_SCOPE`, and writes `data.change_request` once the server accepts `RESPOND`.
    #[serde(default)]
    late_rewrite_count: Option<u64>,
}

fn apply_pending_auto_answer(
    conn: &Connection,
    run_id: &str,
    data: &mut store::LocalData,
) -> Result<()> {
    let raw = crate::inputs::kept(conn, PENDING_AUTO_ANSWER_SCOPE, run_id)?;
    crate::inputs::forget(conn, PENDING_AUTO_ANSWER_SCOPE, run_id)?;
    let Some(v) = raw else {
        return Ok(());
    };
    let pending: PendingAutoAnswer = serde_json::from_value(v).map_err(|_| {
        WorkflowError::internal("The staged automatic requirements answer could not be read.")
    })?;
    if let Some(round) = pending.answer_round {
        data.answers.push(round);
    }
    data.assumed.extend(pending.assumed);
    if let Some(next_count) = pending.late_rewrite_count {
        let notes: Vec<String> = data
            .answers
            .iter_mut()
            .filter_map(|r| {
                std::mem::take(&mut r.unwritten)
                    .then(|| r.note.clone())
                    .flatten()
            })
            .collect();
        crate::inputs::keep(conn, LATE_SCOPE, run_id, &json!({"count": next_count}))?;
        if data.change_request.is_none() {
            data.change_by = Some(crate::orc::asks::PERSON.to_owned());
        }
        let change = match data.change_request.take() {
            Some(c) if !c.trim().is_empty() => format!("{c}\n{}", notes.join("\n")),
            _ => notes.join("\n"),
        };
        data.change_request = Some(clip(&change, MAX_ANSWER_CHARS));
    } else if let Some(text) = pending.change_text {
        let mut all = changes(conn, run_id)?;
        if let Some(words) = pending.person_words {
            all.push(KeptChange::Authored {
                text: words,
                by: Some(crate::orc::asks::PERSON.to_owned()),
            });
        }
        let author = pending
            .change_author
            .unwrap_or_else(|| crate::orc::asks::BY.to_owned());
        all.push(KeptChange::Authored {
            text: text.clone(),
            by: Some(author.clone()),
        });
        crate::inputs::keep(conn, CHANGES_SCOPE, run_id, &json!(all))?;
        data.change_request = Some(text);
        data.change_by = Some(author);
    }
    Ok(())
}

use super::assumed::KeptChange;

/// The changes asked for at approval of requirements run `run_id`, oldest first.
/// A kept list that cannot be read fails here: read as empty, it would lose the person's
/// changes and be written over by the next.
fn changes(conn: &Connection, run_id: &str) -> Result<Vec<KeptChange>> {
    let unreadable = || {
        WorkflowError::internal(
            "The changes asked for at approval of these requirements could not be read.",
        )
    };
    match crate::inputs::kept_strict(conn, CHANGES_SCOPE, run_id)? {
        None => Ok(Vec::new()),
        Some(Ok(v)) => serde_json::from_value(v).map_err(|_| unreadable()),
        Some(Err(_)) => Err(unreadable()),
    }
}

/// The approved document of a work run whose requirements were accepted; `None` when the
/// work's requirements were not accepted. Accepted work without its document fails here
/// rather than planning (or reaching Tamma AI) without it.
pub(crate) fn approved_document(conn: &Connection, wf: &WorkflowRow) -> Result<Option<String>> {
    Ok(approved_requirements(conn, wf)?.map(|a| a.document))
}

/// The approved requirements of a work run, with the run they came from and who approved them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApprovedRequirements {
    pub run_id: String,
    /// The document: what is built, the acceptance criteria, what is out of scope and the
    /// assumptions.
    pub document: String,
    /// `orchestrator` (or legacy `automation`) when approved on the person's behalf; the person
    /// otherwise.
    pub approved_by: Option<String>,
    /// The questions asked while the requirements were gathered and the person's answers
    /// (empty when none were asked).
    pub answers: String,
    pub unanswered_points: Vec<String>,
}

impl ApprovedRequirements {
    /// The id the requirements input goes by (a run id; never content).
    pub(crate) fn input_id(&self) -> String {
        format!("requirements-{}", self.run_id)
    }

    /// The id the person's answers go by.
    pub(crate) fn answers_id(&self) -> String {
        format!("answers-{}", self.run_id)
    }

    /// The answers as a brief line, when questions were asked: the person's own words, and
    /// Tamma's assumptions marked as Tamma's.
    pub(crate) fn answers_line(&self) -> Option<String> {
        (!self.answers.trim().is_empty()).then(|| {
            format!(
                "The answers while the requirements were gathered (given as data). A line marked \"Tamma assumed\" is Tamma's own choice, never the person's words; every other answer is the person's own words:\n{}",
                crate::inputs::fenced("tamma-answers", &self.answers, 32 * 1024)
            )
        })
    }

    fn approval_line(&self) -> &'static str {
        match self.approved_by.as_deref() {
            Some(crate::orc::asks::BY) => {
                "Approved by the orchestrator (automation level, not read by the person)."
            }
            Some("automation") => {
                "Approved by the person's automation level, not read by the person."
            }
            _ => "Approved by the person.",
        }
    }

    /// The document as text, headed by who approved it (the body of [`Self::agent_input`]).
    pub(crate) fn text(&self) -> String {
        let by = self.approval_line();
        format!(
            "Approved requirements and acceptance criteria. {by} Plan and build to them; the reviews check the work against them. Name each acceptance criterion's id (AC-n) in the test that covers it.{}\n\n{}",
            self.open_points_rule(),
            self.fenced_document()
        )
    }

    /// The document, given as data.
    fn fenced_document(&self) -> String {
        crate::inputs::fenced("tamma-requirements", &self.document, 64 * 1024)
    }

    /// The rule for the document's open points (empty when it leaves none open).
    pub(crate) fn open_points_rule(&self) -> &'static str {
        if self.unanswered_points.is_empty() {
            if super::stages::open_points(&self.document).is_empty() {
                ""
            } else {
                " The person already answered the points listed as open in this document. Follow those answers."
            }
        } else {
            " The document leaves points open. Only the person settles an open point: never decide one. Follow the person's answers to them exactly; if a point has no answer from the person, stop and ask instead of choosing. A reviewer treats a plan or change that settles an open point any other way as a blocking issue."
        }
    }

    /// The document as a stage input (`acceptance-criteria`), headed by who approved it.
    pub(crate) fn agent_input(&self) -> crate::ports::AgentInput {
        let by = self.approval_line();
        crate::ports::AgentInput {
            document_id: self.input_id(),
            document_type: DocumentTypeKey::AcceptanceCriteria,
            body: Value::String(format!(
                "Approved requirements and acceptance criteria. {by} Plan and build to them; the reviews check the work against them.{}\n\n{}",
                self.open_points_rule(),
                self.fenced_document()
            )),
        }
    }
}

/// The words a requirements run's asked items are built from: each message of the request
/// (the work run's `input.request_messages`, or the request itself under its message id),
/// then each answer to the questions and each reply to a whole round, then each change asked
/// for at approval. The person's are theirs; what Tamma gave on their behalf is listed as
/// Tamma's assumption ([`crate::asked::SourceKind::Assumption`]), never as their answer.
fn asked_sources(
    row: &RequirementsRunRow,
    data: &store::LocalData,
    work: Option<&WorkflowRow>,
    changes: &[KeptChange],
) -> Vec<crate::asked::Source> {
    use crate::asked::{Source, SourceKind};
    let mut out: Vec<Source> = work
        .and_then(|w| w.params["input"]["request_messages"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some(Source {
                id: m["id"].as_str()?.to_owned(),
                kind: SourceKind::Message,
                text: m["text"].as_str()?.to_owned(),
            })
        })
        .collect();
    if out.is_empty() {
        out.push(Source {
            id: row.request_id.clone().unwrap_or_else(|| row.run_id.clone()),
            kind: SourceKind::Message,
            text: data.request.clone(),
        });
    }
    let kind_of = |person: bool| {
        if person {
            SourceKind::Answer
        } else {
            SourceKind::Assumption
        }
    };
    for (n, round) in data.answers.iter().enumerate() {
        let kind = kind_of(round.by_person());
        for a in &round.answers {
            out.push(Source {
                id: format!("{}:{}", row.run_id, a.question_id),
                kind,
                text: a.answer.clone(),
            });
        }
        if let Some(note) = &round.note {
            out.push(Source {
                id: note_id(&row.run_id, round, n),
                kind,
                text: note.clone(),
            });
        }
    }
    for (n, change) in changes.iter().enumerate() {
        out.push(Source {
            id: format!("{}:change{}", row.run_id, n + 1),
            kind: kind_of(change.by_person()),
            text: change.text().to_owned(),
        });
    }
    out
}

/// The asked-items id of the note of `round`, the `n`th round kept: several busy notes can
/// share a round, so each keeps its own id, and Tamma's note beside the person's in the same
/// round has its own.
fn note_id(run_id: &str, round: &AnswerRound, n: usize) -> String {
    if round.busy {
        format!("{run_id}:r{}:note{n}", round.round)
    } else if round.by_person() {
        format!("{run_id}:r{}:note", round.round)
    } else {
        format!("{run_id}:r{}:tamma-note", round.round)
    }
}

/// What the earlier run in the same thread left (see [`store::earlier_in_thread`]).
fn earlier_run(conn: &Connection, row: &RequirementsRunRow) -> Result<Option<stages::Earlier>> {
    let Some(id) = store::earlier_in_thread(conn, row)? else {
        return Ok(None);
    };
    let Ok(d) = store::data(conn, &id) else {
        return Ok(None);
    };
    let open_points = d
        .document
        .as_deref()
        .map(stages::open_points)
        .unwrap_or(d.seeds);
    Ok(Some(stages::Earlier {
        run_id: id,
        request: match d
            .clarified
            .as_deref()
            .filter(|c| c.trim() != d.request.trim())
        {
            Some(c) => format!("{}\nAs clarified: {c}", d.request),
            None => d.request.clone(),
        },
        qa: stages::qa_text(&d.questions, &d.answers),
        open_points,
        document: d.document,
    }))
}

/// The questions Tamma asked the person in chat before the work started, with their answers
/// (the daemon's own `input.chat_settled` on the work run; see [`crate::orc`]).
fn settled_in_chat(work: Option<&WorkflowRow>) -> Vec<stages::ChatSettled> {
    work.and_then(|w| w.params["input"]["chat_settled"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|qa| {
            let question = qa["question"].as_str()?.trim();
            let answer = qa["answer"].as_str()?.trim();
            (!question.is_empty() && !answer.is_empty()).then(|| stages::ChatSettled {
                question: question.to_owned(),
                answer: answer.to_owned(),
            })
        })
        .collect()
}

/// See [`approved_document`].
pub(crate) fn approved_requirements(
    conn: &Connection,
    wf: &WorkflowRow,
) -> Result<Option<ApprovedRequirements>> {
    let gate = &wf.params["requirements"];
    if gate["state"] != "accepted" {
        return Ok(None);
    }
    let missing = || {
        WorkflowError::invalid(
            "The approved requirements document is missing on this computer. Start the request again.",
        )
    };
    let run_id = gate["run_id"].as_str().ok_or_else(missing)?;
    let data = store::data(conn, run_id).map_err(|_| missing())?;
    let document = data.document.ok_or_else(missing)?;
    // With what the person added on a card since they approved it.
    let document = match crate::asked::load(conn, &wf.workflow_id)? {
        Some(ledger) => crate::asked::amend(&document, &ledger),
        None => document,
    };
    let approved_by = store::load(conn, run_id).ok().and_then(|r| r.answered_by);
    let answers = super::stages::qa_text(&data.questions, &data.answers);
    let mut settled = crate::open_points::settled(conn, &wf.workflow_id)?;
    for qa in settled_in_chat(Some(wf)) {
        settled.push(crate::open_points::Settled {
            point: qa.question,
            answer: qa.answer,
        });
    }
    // Only the person's own answer settles a point, and only a point that is the question
    // itself. A point the writer linked to an answered question (`restates`) was written as
    // Tamma's assumption, never left open (`stages::read_write`). What Tamma chose for a
    // question it was asked is its assumption (#1113), and a round with no `by` settles nothing. The person's chat message
    // passed on settles no point (`passed_on`), whatever the round asked: the open-points card
    // asks again. A reply to the whole round answers its question only when the round asked
    // exactly one; otherwise it only informs.
    for round in data
        .answers
        .iter()
        .filter(|r| r.by_person() && !r.passed_on)
    {
        let prefix = format!("r{}q", round.round);
        let mut asked = data.questions.iter().filter(|q| q.id.starts_with(&prefix));
        let whole_round = round
            .round_reply()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .and_then(|n| match (asked.next(), asked.next()) {
                (Some(only), None) => Some((only.id.clone(), n.to_owned())),
                _ => None,
            });
        let per_question = round
            .answers
            .iter()
            .map(|a| (a.question_id.clone(), a.answer.trim().to_owned()));
        for (question_id, text) in per_question.chain(whole_round) {
            let Some(question) = data
                .questions
                .iter()
                .find(|q| q.id == question_id)
                .filter(|_| !text.is_empty())
            else {
                continue;
            };
            settled.push(crate::open_points::Settled {
                point: question.text.clone(),
                answer: text.to_owned(),
            });
        }
    }
    let unanswered_points = crate::open_points::unanswered(&document, &settled);
    Ok(Some(ApprovedRequirements {
        run_id: run_id.to_owned(),
        document,
        approved_by,
        answers,
        unanswered_points,
    }))
}

/// The thread, request and origin a work run's requirements ran with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequirementsSource {
    pub thread_id: String,
    pub request_id: String,
    pub origin: String,
}

/// What the work run of an accepted server requirements run starts next on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequirementsHandoff {
    /// The workflow the server named (`desktop-issue-cycle`).
    pub next_workflow_id: String,
    /// The same opaque context the requirements run started with (`device_id` is filled in
    /// by the backend).
    pub context: RunContext,
}

impl Workflows {
    /// Installs the Brain backend (`desktop-requirements`). Without it, or while it is not
    /// [`RequirementsBackend::available`], new runs use the local engine.
    pub fn set_requirements_brain(&self, backend: Arc<dyn RequirementsBackend>) {
        *lock(&self.requirements_brain) = Some(backend);
    }

    /// The server workflow (and its context) a work run starts once its requirements were
    /// accepted on the server; `None` for local runs, ungated work, or no named next workflow.
    pub fn requirements_handoff(&self, work: &WorkflowRow) -> Result<Option<RequirementsHandoff>> {
        let gate = &work.params["requirements"];
        if gate["state"] != "accepted" || gate["engine"] == "local" {
            return Ok(None);
        }
        let (Some(run_id), Some(next)) =
            (gate["run_id"].as_str(), gate["next_workflow_id"].as_str())
        else {
            return Ok(None);
        };
        self.read(|c| {
            let row = store::load(c, run_id)?;
            Ok(Some(RequirementsHandoff {
                next_workflow_id: next.to_owned(),
                context: wire_context(c, &row)?,
            }))
        })
    }

    /// Where a work run's requirements came from: its thread, request and origin. The run that
    /// follows (a debug or coding run) starts with them, so the server sees the same run
    /// context. `None` when the work gathered no requirements.
    pub fn requirements_source(&self, work: &WorkflowRow) -> Result<Option<RequirementsSource>> {
        let Some(run_id) = work.params["requirements"]["run_id"].as_str() else {
            return Ok(None);
        };
        self.read(|c| {
            let row = store::load(c, run_id)?;
            Ok(Some(RequirementsSource {
                request_id: row.request_id.clone().unwrap_or_else(|| row.run_id.clone()),
                thread_id: row.thread_id,
                origin: row.origin,
            }))
        })
    }

    /// The request and its approved requirements, for the steps of a work run that this
    /// computer runs for the server (the server never sees either). `None` when the work's
    /// requirements were not accepted.
    pub fn requirements_brief(&self, work: &WorkflowRow) -> Result<Option<String>> {
        let Some(approved) = self.read(|c| approved_requirements(c, work))? else {
            return Ok(None);
        };
        let request = work.params["input"]["original_request"]
            .as_str()
            .or_else(|| work.params["brief"].as_str())
            .unwrap_or_default();
        let mut out = format!("Request:\n{request}\n\n{}", approved.text());
        if let Some(answers) = approved.answers_line() {
            out.push_str("\n\n");
            out.push_str(&answers);
        }
        Ok(Some(out))
    }

    /// Whether chat, issue and connector work starts gather requirements first.
    pub fn requirements_gate_enabled(&self) -> bool {
        self.cfg.requirements.gate_work
    }

    fn requirements_backend(&self, engine: &str) -> Result<Arc<dyn RequirementsBackend>> {
        if engine == "local" {
            return Ok(Arc::new(LocalBackend {
                wait_secs: self.cfg.requirements.wait_secs,
            }));
        }
        lock(&self.requirements_brain).clone().ok_or_else(|| {
            WorkflowError::invalid(
                "Tamma AI is not connected. The requirements run continues when it is.",
            )
        })
    }

    fn requirements_backend_for_new(&self) -> Arc<dyn RequirementsBackend> {
        match lock(&self.requirements_brain).clone() {
            Some(b) if b.available() => b,
            _ => Arc::new(LocalBackend {
                wait_secs: self.cfg.requirements.wait_secs,
            }),
        }
    }

    /// Opens the requirements gate of a new work run, in the run's own start transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_requirements_gate(
        &self,
        tx: &Connection,
        run_id: &str,
        work: &WorkflowRow,
        gate: &RequirementsGate,
        request: &str,
        is_bug: bool,
    ) -> Result<()> {
        let backend = self.requirements_backend_for_new();
        // D15-6b: nested flows always reuse their parent flow's sub-thread; top-level flows
        // default to their own flow sub-thread (`work.flow_thread_id()`, never `orc:<project>`).
        let thread_id = if work.is_nested_flow() {
            work.flow_thread_id().to_owned()
        } else {
            gate.thread_id
                .clone()
                .unwrap_or_else(|| work.flow_thread_id().to_owned())
        };
        for (field, v) in [
            ("thread_id", Some(&thread_id)),
            ("request_id", gate.request_id.as_ref()),
        ] {
            if let Some(v) = v {
                if v.is_empty() || v.chars().count() > 256 || v.chars().any(char::is_control) {
                    return Err(WorkflowError::invalid(format!(
                        "`requirements.{field}` must be 1-256 characters"
                    )));
                }
            }
        }
        let salt = salt(tx)?;
        let wire_thread = wire_id(&salt, "t", &thread_id);
        let wire_project = wire_id(&salt, "p", &work.project_id);
        let now_ms = self.now_ms();
        store::insert(
            tx,
            &NewRun {
                run_id,
                workflow_id: backend.workflow_id(),
                engine: backend.engine(),
                work_workflow_id: Some(&work.workflow_id),
                project_id: &work.project_id,
                thread_id: &thread_id,
                wire_thread_id: &wire_thread,
                wire_project_id: Some(&wire_project),
                request_id: gate.request_id.as_deref(),
                origin: gate.origin.as_str(),
                max_rounds: self.cfg.requirements.max_rounds,
                request,
                is_bug,
                now_ms,
            },
        )?;
        let row = store::load(tx, run_id)?;
        event(tx, "REQUIREMENTS.RUN.STARTED", &row, json!({}))
    }

    /// Drives a requirements run in the background (inline when the host has no kicker).
    pub(crate) fn kick_requirements(&self, run_id: &str) {
        if self.has_kicker() {
            self.kick(run_id);
        } else if let Err(e) = self.recorded_drive(run_id, || self.requirements_drive(run_id)) {
            tracing::warn!(run_id, error = %e, "requirements drive failed");
        }
    }

    /// Drives a requirements run until it waits for the person, ends, or a call fails (the
    /// failure is recorded and the same call is replayed on the next drive). One driver per
    /// run; a drive requested meanwhile makes the active driver look again.
    pub fn requirements_drive(&self, run_id: &str) -> Result<String> {
        {
            let mut driving = lock(&self.driving);
            if let Some(rerun) = driving.get_mut(run_id) {
                *rerun = true;
                drop(driving);
                return self.read(|c| Ok(store::load(c, run_id)?.status));
            }
            driving.insert(run_id.to_owned(), false);
        }
        loop {
            let result = self.requirements_pass(run_id);
            // A wait held for the Orchestrator wakes it now that the pass has committed.
            self.flush_ask_wakes();
            let mut driving = lock(&self.driving);
            if result.is_ok() && driving.get_mut(run_id).is_some_and(std::mem::take) {
                continue;
            }
            driving.remove(run_id);
            if !matches!(result.as_deref(), Ok(status::ACTIVE)) {
                lock(&self.req_brain_roles).remove(run_id);
            }
            self.drive_done.notify_all();
            return result;
        }
    }

    fn requirements_pass(&self, run_id: &str) -> Result<String> {
        let mut write_reruns = 0u32;
        loop {
            let row = self.read(|c| store::load(c, run_id))?;
            if row.status != status::ACTIVE {
                return Ok(row.status);
            }
            // A paused step waits out its delay (or the person's Continue): a recovery, a
            // re-drive or the Orchestrator's resume never runs it early.
            if self
                .read(|c| store::trouble(c, run_id))?
                .paused_at(self.now_ms())
            {
                return Ok(row.status);
            }
            let backend = match self.requirements_backend(&row.engine) {
                Ok(b) => b,
                Err(e) => {
                    self.requirements_error(&row, &e)?;
                    return Ok(row.status);
                }
            };
            let now_ms = self.now_ms();
            let token = row.bookmark_token.clone().unwrap_or_default();
            let mut receipt_status = None;
            let call = match row.phase.as_str() {
                phase::START => {
                    let ctx = self.read(|c| wire_context(c, &row))?;
                    let seq = self.read(|c| store::restart_seq(c, &row.run_id))?;
                    let start_key = if seq == 0 {
                        row.run_id.clone()
                    } else {
                        format!("{}:c{seq}", row.run_id)
                    };
                    backend.start(&start_key, &ctx, row.max_rounds, now_ms)
                }
                phase::STEP => {
                    let receipt: ReqReceipt = match &row.pending_receipt {
                        Some(sent) => serde_json::from_str(sent)?,
                        None => match self.requirements_run_stage(&row, write_reruns) {
                            Ok(StageRun::Receipt(r)) => r,
                            Ok(StageRun::Moved) => continue,
                            Ok(StageRun::Again) => {
                                write_reruns += 1;
                                continue;
                            }
                            Err(e) if e.stable_code() == Some(crate::ports::DAEMON_STOPPING) => {
                                return Ok(row.status);
                            }
                            // Its prompt is still downloading: the run waits as it is and goes
                            // on when the prompt comes.
                            Err(e) if crate::prompt_wait::is_downloading(&e) => {
                                self.wait_for_prompts(&row.run_id, &row.project_id, &e);
                                return Ok(row.status);
                            }
                            Err(e) if e.stable_code() == Some(crate::ports::WAITING_FOR_LIMITS) => {
                                self.requirements_error(&row, &e)?;
                                if let Some(work_id) = &row.work_workflow_id {
                                    if let Ok(wf) =
                                        self.read(|c| crate::engine::load_workflow(c, work_id))
                                    {
                                        let _ = self.wait_for_limits(&wf, &e);
                                    }
                                }
                                return Ok(row.status);
                            }
                            // No account left and none waits on a reset (or the selected program
                            // cannot ask before actions): the work run stops at once, answers are
                            // preserved, and the chat explains why.
                            Err(e)
                                if matches!(
                                    e.stable_code(),
                                    Some(
                                        crate::ports::NO_ACCOUNT
                                            | crate::ports::APPROVAL_GATE_REQUIRED
                                    )
                                ) =>
                            {
                                self.requirements_error(&row, &e)?;
                                self.stop_work_run(&row, &e)?;
                                return Ok(row.status);
                            }
                            Err(e) => return Err(e),
                        },
                    };
                    receipt_status = Some(receipt.status);
                    backend.next_step(&token, row.step_seq, &row.stage, &receipt, now_ms)
                }
                phase::RESPOND => {
                    let wait_id = row.wait.as_ref().map(|w| w.wait_id.as_str());
                    let choice = row.pending_choice.as_deref().unwrap_or_default();
                    // A replay after a restart answers as of when the person answered.
                    let at = row.choice_at_ms.unwrap_or(now_ms);
                    let respond_run_id = row.remote_run_id.as_deref().unwrap_or(&row.run_id);
                    backend.respond(
                        respond_run_id,
                        &token,
                        wait_id.unwrap_or_default(),
                        choice,
                        row.answered_by.as_deref(),
                        at,
                    )
                }
                phase::HUMAN => {
                    return Ok(row.status);
                }
                _ => return Ok(row.status),
            };
            match call {
                Ok(advance) => {
                    self.requirements_apply(run_id, advance)?;
                    if let Some(st) = receipt_status {
                        if self.count_stage_outcome(&row, st)? {
                            return Ok(status::ACTIVE.into());
                        }
                    }
                }
                Err(e)
                    if row.phase == phase::RESPOND
                        && row
                            .answered_by
                            .as_deref()
                            .is_some_and(|b| b != crate::orc::asks::PERSON)
                        && e.stable_code() == Some(crate::devruns::ANSWER_IS_THE_PERSONS) =>
                {
                    self.requirements_back_to_person(&row)?;
                    return Ok(status::ACTIVE.into());
                }
                Err(e) if e.stable_code() == Some(crate::inputs::WORKFLOW_NOT_AVAILABLE) => {
                    if has_server_run(&row) {
                        self.requirements_error(&row, &e)?;
                        return Ok(row.status);
                    }
                    self.requirements_apply(
                        run_id,
                        Advance {
                            token,
                            decision: ReqDecision::Halt {
                                code: "workflow_not_available".into(),
                                message: crate::inputs::WORKFLOW_NOT_AVAILABLE_MESSAGE.into(),
                            },
                            remote_run_id: None,
                        },
                    )?;
                    self.stop_work_run(&row, &e)?;
                    return Ok(status::HALTED.into());
                }
                Err(e) if crate::inputs::is_update_required_code(e.stable_code()) => {
                    if has_server_run(&row) {
                        let wait = WorkflowError::coded(
                            tamma_core::ErrorCode::InvalidRequest,
                            e.stable_code()
                                .unwrap_or(crate::inputs::CLIENT_UPDATE_REQUIRED),
                            crate::inputs::CLIENT_UPDATE_WAITING_MESSAGE,
                        );
                        self.requirements_error(&row, &wait)?;
                        return Ok(row.status);
                    }
                    self.requirements_apply(
                        run_id,
                        Advance {
                            token,
                            decision: ReqDecision::Halt {
                                code: "client_update_required".into(),
                                message: crate::inputs::CLIENT_UPDATE_REQUIRED_MESSAGE.into(),
                            },
                            remote_run_id: None,
                        },
                    )?;
                    self.stop_work_run(&row, &e)?;
                    return Ok(status::HALTED.into());
                }
                Err(e) => {
                    self.requirements_error(&row, &e)?;
                    return Ok(row.status);
                }
            }
        }
    }

    /// Counts a step's outcome in the run's trouble with it ([`store::StageTrouble`], kept
    /// across restarts and resumes). Every reply that did not succeed (failed, sent back for
    /// revision, blocked) is one streak; three failed ones in it, or eight of any kind, pause
    /// the step for [`STAGE_RETRY_MS`] with a chat note. After [`MAX_STAGE_PAUSES`] pauses in a
    /// row it stops the run instead, and says why. A step that succeeds clears it all. `true`
    /// when the step was paused or stopped (the pass ends).
    fn count_stage_outcome(
        &self,
        row: &RequirementsRunRow,
        outcome: super::ReceiptStatus,
    ) -> Result<bool> {
        use super::ReceiptStatus;
        let now_ms = self.now_ms();
        // Read, counted and written in one transaction: a Continue that releases the step
        // meanwhile ([`store::release_trouble`]) is never overwritten by a stale count.
        let (t, why) = self.tx(|tx| {
            let mut t = store::trouble(tx, &row.run_id)?;
            if outcome == ReceiptStatus::Succeeded {
                if t != store::StageTrouble::default() {
                    store::set_trouble(tx, &row.run_id, &store::StageTrouble::default())?;
                }
                return Ok((store::StageTrouble::default(), None));
            }
            t.in_a_row = t.in_a_row.saturating_add(1);
            if outcome == ReceiptStatus::Failed {
                t.failed = t.failed.saturating_add(1);
            }
            let why = if t.failed >= MAX_STAGE_FAILURES {
                Some(format!(
                    "The requirements {} step failed {} times in a row",
                    row.stage, t.failed
                ))
            } else if t.in_a_row >= MAX_STAGE_TROUBLE {
                Some(format!(
                    "The requirements {} step did not give a usable reply {} times in a row",
                    row.stage, t.in_a_row
                ))
            } else {
                None
            };
            if why.is_some() {
                t.in_a_row = 0;
                t.failed = 0;
                if t.pauses >= MAX_STAGE_PAUSES {
                    // Paused enough: the run stops, and only a Continue tries it again.
                    t.paused_until_ms = Some(i64::MAX);
                } else {
                    t.pauses += 1;
                    t.paused_until_ms = Some(now_ms.saturating_add(STAGE_RETRY_MS));
                }
            }
            store::set_trouble(tx, &row.run_id, &t)?;
            Ok((t, why))
        })?;
        let Some(why) = why else {
            if t.failed >= 2 {
                std::thread::sleep(std::time::Duration::from_millis(100 * u64::from(t.failed)));
            }
            return Ok(false);
        };
        if t.paused_until_ms == Some(i64::MAX) {
            let e = WorkflowError::coded(
                tamma_core::ErrorCode::Internal,
                crate::ports::REQUIREMENTS_STALLED,
                format!(
                    "{why} again after Tamma paused it {} times, so Tamma stopped the run. Check the accounts in Settings → AI accounts, then press Continue.",
                    t.pauses
                ),
            );
            self.requirements_error(row, &e)?;
            self.stop_work_run(row, &e)?;
            return Ok(true);
        }
        let e = WorkflowError::internal(format!(
            "Requirements stage failed repeatedly: {why}; pausing before retrying."
        ));
        self.requirements_error(row, &e)?;
        // Never a silent pause: the work run waits a while, says so in the chat, and tries
        // the step again by itself.
        self.pause_work_run(row, &why)?;
        Ok(true)
    }

    /// Stops the work run this requirements run belongs to with `e` (the thread says why, and
    /// the Orchestrator is told): its step would otherwise sit at "Working" with nothing
    /// running.
    fn stop_work_run(&self, row: &RequirementsRunRow, e: &WorkflowError) -> Result<()> {
        match self.work_run_of(row) {
            Some(wf) => {
                self.fail_workflow(&wf, e)?;
            }
            // No work run to stop: the chat still hears why.
            None => {
                let text = match crate::ports::accounts_of(&e.message) {
                    Some(accounts) => format!(
                        "No account can run the requirements {} step, so Tamma stopped.\n{}\nWhen an account is back or signed in again, press Continue.",
                        row.stage,
                        tamma_providers::health::accounts_lines(&accounts)
                    ),
                    None => format!(
                        "The requirements {} step stopped: {}",
                        row.stage,
                        tamma_core::redact::sanitize(crate::ports::without_accounts(&e.message), 300)
                    ),
                };
                let now = self.now();
                self.tx(|tx| {
                    let _ = thread_note(tx, row, &text, &now)?;
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    /// Parks the work run this requirements run belongs to for [`STAGE_RETRY_MS`] and says so
    /// in the chat (`why`); the backoff sweep then resumes it, which drives the step again.
    fn pause_work_run(&self, row: &RequirementsRunRow, why: &str) -> Result<()> {
        let minutes = STAGE_RETRY_MS / 60_000;
        let text =
            format!("{why}, so Tamma paused it. It tries again by itself in {minutes} minutes.");
        let retry_after_ms = self.now_ms().saturating_add(STAGE_RETRY_MS);
        if let Some(wf) = self.work_run_of(row) {
            if self.pause_for_retry(&wf, retry_after_ms, &text)? {
                return Ok(());
            }
        }
        // No work run Tamma could park (none, or it stopped or waits on something else):
        // nothing tries the step again by itself, so the chat says how to.
        let text = format!("{why}, so Tamma paused it. Press Continue to try it again.");
        let now = self.now();
        self.tx(|tx| {
            let _ = thread_note(tx, row, &text, &now)?;
            Ok(())
        })
    }

    /// The work run this requirements run belongs to, when there is one and it loads.
    fn work_run_of(&self, row: &RequirementsRunRow) -> Option<crate::engine::WorkflowRow> {
        let Some(work_id) = &row.work_workflow_id else {
            tracing::warn!(run_id = %row.run_id, "requirements run has no work run to tell");
            return None;
        };
        match self.read(|c| crate::engine::load_workflow(c, work_id)) {
            Ok(wf) => Some(wf),
            Err(e) => {
                tracing::warn!(run_id = %row.run_id, work_id, error = %e, "work run did not load");
                None
            }
        }
    }

    fn requirements_back_to_person(&self, row: &RequirementsRunRow) -> Result<()> {
        let now_ms = self.now_ms();
        self.tx(|tx| {
            crate::inputs::forget(tx, PENDING_AUTO_ANSWER_SCOPE, &row.run_id)?;
            let mut cur = store::load(tx, &row.run_id)?;
            if cur.status != status::ACTIVE || cur.phase != phase::RESPOND {
                return Ok(());
            }
            cur.phase = phase::HUMAN.into();
            cur.waiting_for = "human".into();
            cur.pending_choice = None;
            cur.choice_at_ms = None;
            cur.choice_command_id = None;
            cur.answered_by = None;
            cur.answered_on_device_id = None;
            cur.last_error = None;
            store::set_last_error_code(tx, &cur.run_id, None)?;
            if let Some(w) = cur.wait.as_mut() {
                crate::inputs::keep(tx, PERSON_ONLY_WAIT_SCOPE, &cur.run_id, &json!(w.wait_id))?;
                for opt in &mut w.options {
                    opt.orchestrator = false;
                }
            }
            cur.updated_at_ms = now_ms;
            store::save(tx, &cur)?;
            crate::engine::set_stage_waiting_on_person(
                tx,
                cur.work_workflow_id.as_deref(),
                true,
                "requirements",
            )?;
            Ok(())
        })
    }

    fn requirements_error(&self, row: &RequirementsRunRow, e: &WorkflowError) -> Result<()> {
        let code = e.stable_code().map(str::to_owned);
        let is_update_wait = crate::inputs::is_update_required_code(code.as_deref());
        let is_not_available = code.as_deref() == Some(crate::inputs::WORKFLOW_NOT_AVAILABLE);
        // A step no account can run carries every account in its message: the log gets only
        // its first line and a count ([`crate::ports::loggable`]).
        tracing::warn!(
            run_id = %row.run_id,
            code = code.as_deref().unwrap_or_default(),
            error = %crate::ports::loggable(&e.message),
            "requirements call failed"
        );
        let message = tamma_core::redact::sanitize(&e.message, 300);
        let now_ms = self.now_ms();
        let now_ts = self.now();
        self.tx(|tx| {
            let was_code = store::last_error_code(tx, &row.run_id)?;
            let was_update_wait = crate::inputs::is_update_required_code(was_code.as_deref());
            let was_not_available =
                was_code.as_deref() == Some(crate::inputs::WORKFLOW_NOT_AVAILABLE);
            let already_noted = store::update_wait_noted(tx, &row.run_id)?;
            store::set_last_error_code(tx, &row.run_id, code.as_deref())?;
            if is_update_wait {
                store::set_update_wait_noted(tx, &row.run_id, true)?;
            }
            tx.execute(
                "UPDATE requirements_runs SET last_error = ?2, updated_at_ms = ?3 WHERE run_id = ?1",
                params![row.run_id, message, now_ms],
            )?;
            if is_update_wait != was_update_wait || is_not_available != was_not_available {
                let now = store::load(tx, &row.run_id)?;
                let reason = if is_update_wait {
                    crate::engine::STALLED_UPDATE_REQUIRED
                } else {
                    crate::engine::CODING_STALLED_CALL_FAILED
                };
                event(
                    tx,
                    "REQUIREMENTS.RUN.STALLED",
                    &now,
                    json!({
                        "reasonCode": reason,
                        "errorCode": code.as_deref().unwrap_or_default(),
                    }),
                )?;
            }
            if is_update_wait && !already_noted {
                let now = store::load(tx, &row.run_id)?;
                update_waiting_note(tx, &now, &now_ts)?;
            }
            Ok(())
        })?;
        if is_update_wait {
            lock(&self.update_wait_tried).insert(row.run_id.clone());
        }
        Ok(())
    }

    /// Runs the current stage here and records its receipt before it is sent, so a retry
    /// sends the same receipt. A document written while the person's answers grew is written
    /// again with all of them (`Again`, at most [`MAX_WRITE_RERUNS`] times per drive).
    fn requirements_run_stage(
        &self,
        row: &RequirementsRunRow,
        write_reruns: u32,
    ) -> Result<StageRun> {
        let data = self.read(|c| store::data(c, &row.run_id))?;
        let work = match row.work_workflow_id.as_deref() {
            Some(id) => self.read(|c| load_workflow(c, id)).ok(),
            None => None,
        };
        // Why this write was sent back, and every code it was sent back for since its last
        // written document.
        let retry = if row.stage == WRITE {
            self.read(|c| crate::inputs::kept(c, RETRY_SCOPE, &row.run_id))?
        } else {
            None
        };
        let inp = StageInputs {
            issue_id: work.as_ref().map(|w| w.issue_id.clone()),
            request: data.request.clone(),
            clarified: data.clarified.clone(),
            seeds: data.seeds.clone(),
            asked: data.questions.clone(),
            answers: data.answers.clone(),
            change: data.change_request.clone(),
            change_by: data.change_by.clone(),
            is_change: row.stage == INCORPORATE && data.change_request.is_some(),
            assumed: row.assumed,
            assumption_reason: data.assumption_reason.clone(),
            cause_unknown: row.cause_unknown,
            round: row.round,
            is_bug: data.is_bug,
            document: data.document.clone(),
            retry_note: retry
                .as_ref()
                .and_then(|v| v["note"].as_str().map(str::to_owned)),
            sent_back: retry.as_ref().map(sent_back_codes).unwrap_or_default(),
            earlier: self.read(|c| earlier_run(c, row))?,
            settled_in_chat: settled_in_chat(work.as_ref()),
            asked_items: if row.stage == WRITE {
                let changes = self.read(|c| changes(c, &row.run_id))?;
                crate::asked::build(&asked_sources(row, &data, work.as_ref(), &changes))
            } else {
                crate::asked::Ledger::default()
            },
        };
        // A round that comes from a change at approval is assessed with the change, never by
        // Jev from the first request alone.
        let may_use_jev = row.stage == ASSESS
            && row.round == 0
            && data.answers.is_empty()
            && data.change_request.is_none();
        let jev = may_use_jev
            .then(|| {
                let correlation = work
                    .as_ref()
                    .and_then(|w| w.correlation_id.parse().ok())
                    .unwrap_or_else(uuid::Uuid::now_v7);
                crate::lifecycle::clarity::decide(
                    self.cfg.ports.decisions.as_ref(),
                    &data.request,
                    false,
                    correlation,
                )
            })
            .flatten()
            .and_then(|action| stages::assess_from_jev(action, &inp));
        let decided_by_jev = jev.is_some();
        let out = match jev {
            Some(out) => out,
            None => {
                let Some(action) = stages::prompt_action(&row.stage) else {
                    return Err(WorkflowError::internal(format!(
                        "no requirements stage {}",
                        row.stage
                    )));
                };
                let repo = match work.as_ref().and_then(|w| w.params["repo_path"].as_str()) {
                    Some(p) => Some(std::path::PathBuf::from(p)),
                    None => self.known_project_folder(&row.project_id)?,
                };
                let source = lock(&self.role_prompts).clone();
                let role_prompt = match source
                    .map(|src| src(repo.as_deref(), stages::PROMPT_ROLE, action))
                {
                    Some(Ok(p)) => Some(p),
                    // Still downloading: the stage waits for it, never runs without it.
                    Some(Err(e)) if crate::prompt_wait::is_downloading(&e) => return Err(e),
                    Some(Err(e)) => {
                        tracing::warn!(action, error = %e, "requirements prompt cell unavailable");
                        None
                    }
                    None => None,
                };
                let op_id = format!("{}-{}-{}", row.run_id, row.stage, row.step_seq);
                let live_turn_id = uuid::Uuid::now_v7().to_string();
                let workflow_id = row
                    .work_workflow_id
                    .clone()
                    .unwrap_or_else(|| row.run_id.clone());
                // What the turn gets is checked against the run's own data, and recorded.
                let definition = if row.engine == "local" {
                    super::LOCAL_WORKFLOW_ID
                } else {
                    super::BRAIN_WORKFLOW_ID
                };
                let brain_role = lock(&self.req_brain_roles).get(&row.run_id).cloned();
                let (set, available) = stages::inputs(definition, &row.run_id, &row.stage, &inp);
                let set = set.with_brain_role(brain_role.as_deref());
                set.enforce(&available)?;
                self.tx(|tx| {
                    if may_use_jev && !req_stepped_recorded(tx, &row.run_id, row.step_seq)? {
                        let mut extra = json!({
                            "stepSeq": row.step_seq,
                            "role": tamma_providers::roles::recorded_role(Some(stages::ROUTING_ROLE)),
                        });
                        if let Some(br) = brain_role.as_deref().filter(|r| !r.is_empty()) {
                            extra["brainRole"] = json!(br);
                        }
                        event(tx, "REQUIREMENTS.RUN.STEPPED", row, extra)?;
                    }
                    crate::inputs::record(
                        tx,
                        crate::inputs::TurnOf {
                            workflow_id: &workflow_id,
                            project_id: &row.project_id,
                            run_id: Some(&row.run_id),
                            turn_id: &op_id,
                            live_turn_id: Some(&live_turn_id),
                        },
                        &set,
                    )
                })?;
                // The work run's dial: a read under it is decided by the rules, never sent to
                // the person. Read-only, and no project commands: the turn runs in the
                // person's own checkout, where no check is pinned. Without the work row (as in
                // the devruns driver), the global dial alone: never the default dial 0.
                let mut _turn_temp: Option<TurnTemp> = None;
                let approval_policy = match work.as_ref() {
                    Some(work) => self.person_checkout_policy(work)?,
                    None => {
                        // Its own private temp folder (0700), removed when the turn ends, so
                        // the OS sandbox stays armed.
                        let id = format!("req-{}", uuid::Uuid::now_v7());
                        let scratch_dir =
                            crate::evidence::ensure_run_temp_dir(&self.cfg.dir, &id).ok();
                        if scratch_dir.is_some() {
                            _turn_temp = Some(TurnTemp {
                                dir: self.cfg.dir.clone(),
                                id,
                            });
                        }
                        tamma_providers::approvals::ReadPolicy {
                            dial: self.read(crate::policy::load_policy)?.global_dial,
                            net: self.net_hosts_for(&row.project_id),
                            project_root: repo.clone(),
                            scratch_dir,
                            ..Default::default()
                        }
                    }
                };
                let mut prompt = stages::prompt(&row.stage, role_prompt.as_deref(), &inp);
                let reads: Vec<String> = self
                    .read(|c| crate::inputs::kept(c, READS_SCOPE, &row.run_id))?
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                prompt.push_str(&stages::read_stage_results(&reads, &inp));
                let turn = RequirementsTurn {
                    op_id,
                    workflow_id,
                    project_id: row.project_id.clone(),
                    cwd: repo,
                    approval_policy,
                    stage: row.stage.clone(),
                    action: action.into(),
                    brain_role,
                    live_turn_id: Some(live_turn_id),
                    prompt,
                };
                let reply = self.cfg.ports.requirements.turn(&turn);
                if let Err(err) = &reply {
                    // No account can run the step (every one out, refused or signed out): not a
                    // failed stage to try again, the run waits or stops and the chat says why.
                    if matches!(
                        err.reason.as_deref(),
                        Some(
                            crate::ports::WAITING_FOR_LIMITS
                                | crate::ports::DAEMON_STOPPING
                                | crate::ports::NO_ACCOUNT
                                | crate::ports::APPROVAL_GATE_REQUIRED
                        )
                    ) {
                        let code = err
                            .reason
                            .as_deref()
                            .unwrap_or(crate::ports::WAITING_FOR_LIMITS);
                        return Err(WorkflowError::coded(
                            tamma_core::ErrorCode::Conflict,
                            code,
                            err.message.clone(),
                        ));
                    }
                }
                stages::read_reply(&row.stage, &inp, reply)
            }
        };
        let now_ms = self.now_ms();
        self.tx(|tx| {
            let mut r = store::load(tx, &row.run_id)?;
            if r.status != status::ACTIVE
                || r.phase != phase::STEP
                || r.step_seq != row.step_seq
                || r.pending_receipt.is_some()
            {
                return Ok(StageRun::Moved);
            }
            let mut d = store::data(tx, &row.run_id)?;
            if row.stage == WRITE && out.document.is_some() {
                // Answers the person gave while the writer worked (busy notes) are in the
                // document before the person sees it.
                let seen = data.answers.len().min(d.answers.len());
                if d.answers.len() > seen {
                    if write_reruns < MAX_WRITE_RERUNS {
                        return Ok(StageRun::Again);
                    }
                    for round in &mut d.answers[seen..] {
                        round.unwritten = true;
                    }
                }
                for round in &mut d.answers[..seen] {
                    round.unwritten = false;
                }
            }
            if let Some(seeds) = &out.seeds {
                d.seeds.clone_from(seeds);
            }
            // The person already answered Tamma's questions in chat before this work started,
            // and their setting accepts requirements: what the assessment still finds unclear
            // is Tamma's to decide, stated under assumptions, never a second round of
            // questions (the v0.1.54 benchmark asked five more, then waited for approval).
            // A request that conflicts with itself still escalates; an open point the writer
            // cannot decide still goes to the person.
            let mut receipt = out.receipt.clone();
            if row.stage == ASSESS
                && receipt.verdict == Some(Verdict::Clarify)
                && !inp.settled_in_chat.is_empty()
                && r.engine == "local"
                && crate::policy::decide(tx, &DocumentTypeKey::AcceptanceCriteria.action_key())?
                    .automated
            {
                receipt.verdict = Some(Verdict::Proceed);
                r.assumed = true;
                d.assumption_reason = Some(stages::SETTLED_IN_CHAT.into());
                thread_note(
                    tx,
                    &r,
                    "You already answered Tamma's questions in chat, so Tamma does not ask more: it states its decisions on the details left as assumptions in the requirements.",
                    &self.now(),
                )?;
            }
            if let Some(c) = &out.clarified {
                d.clarified = Some(c.clone());
            }
            if let Some(doc) = &out.document {
                d.document = Some(doc.clone());
                // The work run keeps the asked items its requirements were checked against,
                // with any the person must keep or drop.
                if let Some(work_id) = row.work_workflow_id.as_deref() {
                    crate::asked::store(
                        tx,
                        work_id,
                        &row.run_id,
                        inp.asked_items.clone(),
                        &out.asked_proposals,
                    )?;
                }
            }
            // Why a write was sent back reaches the next attempt; a written document clears it.
            if row.stage == WRITE {
                match &out.retry_note {
                    Some(note) => {
                        let mut codes = inp.sent_back.clone();
                        if let Some(code) = out.retry_code {
                            if !codes.iter().any(|c| c == code) {
                                codes.push(code.to_owned());
                            }
                        }
                        crate::inputs::keep(
                            tx,
                            RETRY_SCOPE,
                            &row.run_id,
                            &json!({"note": note, "code": out.retry_code, "codes": codes}),
                        )?
                    }
                    None if out.document.is_some() => {
                        crate::inputs::forget(tx, RETRY_SCOPE, &row.run_id)?
                    }
                    None => {}
                }
                // A change asked at approval stays until the document is written again: the
                // writer applies it to the document it changes.
                if out.document.is_some() {
                    d.change_request = None;
                }
                // The written document's own assumptions replace its earlier ones; the
                // Orchestrator's stay.
                if let Some(entries) = &out.assumptions {
                    d.assumed.retain(|a| a.from != super::assumed::DOCUMENT);
                    d.assumed.extend(entries.iter().cloned().map(|e| {
                        super::assumed::Assumed::of_entry(e, "tamma", super::assumed::DOCUMENT)
                    }));
                }
            }
            for q in &out.local_questions {
                match d.questions.iter_mut().find(|x| x.id == q.id) {
                    Some(x) => *x = q.clone(),
                    None => d.questions.push(q.clone()),
                }
            }
            if out.receipt.cause_unknown == Some(true) {
                r.cause_unknown = true;
            }
            // The server sees each question only as a salted fingerprint of its wording (the
            // same question gives the same fingerprint, so a repeat is still dropped) and its
            // options only by number; the wording stays here.
            let salt = salt(tx)?;
            for q in &mut receipt.questions {
                let local = out.local_questions.iter().find(|l| l.id == q.id);
                let key = policy::question_key(local.map_or(q.text.as_str(), |l| l.text.as_str()));
                q.text = wire_id(&salt, "q", &key);
                q.options = (1..=q.options.len())
                    .map(|i| format!("option {i}"))
                    .collect();
            }
            r.pending_receipt = Some(serde_json::to_string(&receipt)?);
            r.updated_at_ms = now_ms;
            store::save(tx, &r)?;
            store::save_data(tx, &row.run_id, &d)?;
            if decided_by_jev && !req_stepped_recorded(tx, &r.run_id, r.step_seq)? {
                event(
                    tx,
                    "REQUIREMENTS.RUN.STEPPED",
                    &r,
                    json!({
                        "stepSeq": r.step_seq,
                        "executor": "tamma",
                        "decidedBy": "jev",
                    }),
                )?;
            }
            Ok(StageRun::Receipt(receipt))
        })
    }

    /// Records one backend answer: the token, the new stage or wait, or the run's end.
    fn requirements_apply(&self, run_id: &str, advance: Advance) -> Result<()> {
        let now_ms = self.now_ms();
        let now = self.now();
        let after = self.tx(|tx| {
            let mut row = store::load(tx, run_id)?;
            if row.status != status::ACTIVE {
                if row.status != status::CANCELLED {
                    return Ok(WorkAfter::Nothing);
                }
                if advance.decision.is_terminal() {
                    // The server's run ended too: nothing left to end there.
                    row.bookmark_token = None;
                    store::save(tx, &row)?;
                    return Ok(WorkAfter::Nothing);
                }
                // Cancelled while a start or a step was in flight: the server moved on to a
                // new token (a cancel sent with the old one fails there). Keep the newest token
                // and end the server's run with it.
                if row.bookmark_token.as_deref() == Some(advance.token.as_str()) {
                    return Ok(WorkAfter::Nothing);
                }
                row.bookmark_token = Some(advance.token.clone());
                if advance.remote_run_id.is_some() {
                    row.remote_run_id.clone_from(&advance.remote_run_id);
                }
                store::save(tx, &row)?;
                return Ok(WorkAfter::CancelRemote(
                    row.run_id.clone(),
                    row.engine.clone(),
                    advance.token.clone(),
                ));
            }
            let mut data = store::data(tx, run_id)?;
            let sent: Option<ReqReceipt> = row
                .pending_receipt
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok());
            let choice = row.pending_choice.take();
            row.choice_at_ms = None;
            row.choice_command_id = None;
            let (prev_stage, prev_phase) = (row.stage.clone(), row.phase.clone());
            row.bookmark_token = Some(advance.token.clone());
            if let Some(id) = &advance.remote_run_id {
                row.remote_run_id = Some(id.clone());
            }
            row.pending_receipt = None;
            row.last_error = None;
            store::set_last_error_code(tx, run_id, None)?;
            store::set_update_wait_noted(tx, run_id, false)?;
            row.updated_at_ms = now_ms;
            let mut after = WorkAfter::Nothing;
            match advance.decision {
                ReqDecision::Execute {
                    stage_id,
                    step_seq,
                    brain_role,
                    reads_stages,
                } => {
                    if prev_phase == phase::RESPOND {
                        apply_pending_auto_answer(tx, run_id, &mut data)?;
                    }
                    if reads_stages.is_empty() {
                        crate::inputs::forget(tx, READS_SCOPE, &row.run_id)?;
                    } else {
                        crate::inputs::keep(tx, READS_SCOPE, &row.run_id, &json!(reads_stages))?;
                    }
                    match brain_role.as_deref().filter(|r| !r.is_empty()) {
                        Some(br) => {
                            lock(&self.req_brain_roles).insert(row.run_id.clone(), br.to_owned());
                        }
                        None => {
                            lock(&self.req_brain_roles).remove(&row.run_id);
                        }
                    }
                    if stage_id == WRITE && !row.assumed {
                        let clarify_or_escalate = matches!(
                            sent.as_ref().and_then(|s| s.verdict),
                            Some(Verdict::Clarify | Verdict::Escalate)
                        );
                        let reason = match (prev_phase.as_str(), prev_stage.as_str()) {
                            (phase::RESPOND, ASK) if choice.as_deref() == Some(policy::CHOICE_PROCEED) => {
                                if row.answered_by.as_deref() == Some("person") {
                                    Some(policy::REASON_USER_SKIPPED)
                                } else {
                                    Some(policy::REASON_SKIPPED_NOT_BY_PERSON)
                                }
                            }
                            (phase::STEP, ASSESS) if clarify_or_escalate && row.round >= row.max_rounds => Some("round_cap"),
                            (phase::STEP, ASSESS) if clarify_or_escalate => Some("no_new_questions"),
                            (phase::STEP, ASK) => Some("no_new_questions"),
                            _ => None,
                        };
                        if let Some(reason) = reason {
                            row.assumed = true;
                            data.assumption_reason.get_or_insert_with(|| reason.into());
                        }
                    }
                    let moved = stage_id != row.stage || step_seq != row.step_seq;
                    row.stage = stage_id;
                    row.step_seq = step_seq;
                    row.phase = phase::STEP.into();
                    row.waiting_for = "step".into();
                    row.wait = None;
                    let may_use_jev = row.stage == ASSESS
                        && row.round == 0
                        && data.answers.is_empty()
                        && data.change_request.is_none();
                    if moved && !may_use_jev {
                        // A write sent back runs again: its step says why, as a closed code.
                        let sent_back = if row.stage == WRITE && prev_stage == WRITE {
                            crate::inputs::kept(tx, RETRY_SCOPE, &row.run_id)?
                                .and_then(|v| v["code"].as_str().map(str::to_owned))
                        } else {
                            None
                        };
                        let mut extra = json!({
                            "stepSeq": step_seq,
                            "role": tamma_providers::roles::recorded_role(Some(stages::ROUTING_ROLE)),
                        });
                        if let Some(br) = brain_role.as_deref().filter(|r| !r.is_empty()) {
                            extra["brainRole"] = json!(br);
                        }
                        if let Some(code) = sent_back {
                            extra["sentBack"] = json!(code);
                        }
                        event(tx, "REQUIREMENTS.RUN.STEPPED", &row, extra)?;
                    }
                }
                ReqDecision::Await(mut w) => {
                    // If the server handed the wait back instead of advancing, discard any staged
                    // automatic answer so it never enters local history.
                    crate::inputs::forget(tx, PENDING_AUTO_ANSWER_SCOPE, run_id)?;
                    let fresh = row.wait.as_ref().map(|x| x.wait_id.as_str()) != Some(w.wait_id.as_str());
                    if fresh && w.stage_id == ASK {
                        row.round += 1;
                        // The round keeps only the questions its wait shows: one the policy
                        // dropped (asked before) is not this round's, so a reply to the one
                        // question shown settles it.
                        let prefix = format!("r{}q", row.round);
                        data.questions.retain(|q| {
                            !q.id.starts_with(&prefix) || w.questions.iter().any(|s| s.id == q.id)
                        });
                    }
                    overlay_local_wording(&mut w.questions, &data.questions);
                    if w.assumed {
                        row.assumed = true;
                        if let Some(reason) = w.assumption_reason.as_deref() {
                            data.assumption_reason.get_or_insert_with(|| reason.into());
                        }
                    }
                    row.stage = w.stage_id.clone();
                    row.phase = phase::HUMAN.into();
                    row.waiting_for = "human".into();
                    let questions = w.questions.len();
                    let wait_id = w.wait_id.clone();
                    let kind = w.kind.clone();
                    // A Tamma AI wait the cell marked for the Orchestrator, with no deadline,
                    // takes an answer on the person's behalf only for a marked choice.
                    let wait_person_only = is_person_only_wait(tx, run_id, &w.wait_id)?;
                    let may_approve =
                        !wait_person_only && super::auto_answer_allowed(&w, policy::CHOICE_APPROVE);
                    let may_change =
                        !wait_person_only && super::auto_answer_allowed(&w, policy::CHOICE_CHANGE);
                    // Both Local and Brain approval waits follow the automation level of the
                    // action the wait names (e.g. `doc.accept.acceptance_criteria`); a wait
                    // that names no action keeps asking the person. At or above the level, the
                    // orchestrator approves on the person's behalf; below the level, it
                    // escalates to the person. Never auto-approve a document that settles
                    // anything by assumption, leaves points open, or has unwritten late
                    // messages: the person sees those (unless they chose to skip questions).
                    let on_assumptions = approval_on_assumptions(tx, &row, &data, &w);
                    // A message the person routed as an answer after the document was written:
                    // the document is written again with it, never shown without it.
                    // At most MAX_LATE_CHANGES times per run; after that the person sees the
                    // document, told that a message may be missing from it.
                    let unwritten = fresh
                        && row.stage == APPROVE
                        && data.answers.iter().any(|r| r.unwritten);
                    let late_used = if unwritten {
                        crate::inputs::kept(tx, LATE_SCOPE, run_id)?
                            .and_then(|v| v["count"].as_u64())
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    let late = unwritten && late_used < u64::from(MAX_LATE_CHANGES) && may_change;
                    let ask_decision = if row.stage == ASK
                        && questions > 0
                        && w.options.iter().any(|o| o.id == policy::CHOICE_ANSWER)
                    {
                        Some(crate::policy::decide(
                            tx,
                            crate::policy::RESOLVE_AMBIGUITY_ACTION_KEY,
                        )?)
                    } else {
                        None
                    };
                    let approve_decision = if row.stage == APPROVE {
                        evaluate_approval_policy(tx, &row, &data, &w)?.ok()
                    } else {
                        None
                    };
                    let automated = may_approve
                        && approve_decision
                            .as_ref()
                            .is_some_and(is_automated_threshold);
                    row.wait = Some(w);
                    if fresh {
                        let note: String = if late {
                            "Your message arrived after the requirements were written; they are being written again with it.".into()
                        } else if unwritten {
                            "The requirements have been written, but a message you sent while they were being written may be missing. Check them, then approve the requirements or ask for a change.".into()
                        } else if row.stage == ASK {
                            if questions == 1 {
                                format!("Tamma has a question before planning (round {}).", row.round)
                            } else {
                                format!("Tamma has {questions} questions before planning (round {}).", row.round)
                            }
                        } else if automated {
                            "The requirements have been written; your automation level approves them.".into()
                        } else if on_assumptions {
                            "The requirements have been written with assumptions for you to check. Check them, then approve the requirements or ask for a change.".into()
                        } else {
                            "The requirements have been written. Approve them or ask for a change.".into()
                        };
                        // The Orchestrator's run asks the Orchestrator first ONLY when the
                        // Orchestrator can actually act on the wait. Requirements ask-stage
                        // questions are gated by `orc.resolve.ambiguity`, and `APPROVE` waits
                        // with assumptions, open points, unwritten messages, or no action key
                        // can ONLY be approved by the person — send those straight to the person
                        // so they are never asked once by the Orchestrator in chat and again on
                        // the requirements card.
                        let allow_hold = if row.stage == APPROVE {
                            !on_assumptions && !unwritten && approve_decision.is_some()
                        } else {
                            ask_decision.as_ref().is_none_or(|d| {
                                !d.always_escalate
                                    && d.decision == crate::governance::Decision::Automated
                            })
                        };
                        let held = !automated
                            && !late
                            && allow_hold
                            && self.hold_requirements_wait(tx, &row, &note, &now)?;
                        let mut payload = json!({"waitId": wait_id, "kind": kind, "questions": questions, "automated": automated || late});
                        if let Some(d) = ask_decision.as_ref().or(approve_decision.as_ref()) {
                            payload["actionKey"] = json!(d.action_key);
                            payload["decision"] = json!(d.decision);
                        }
                        if held {
                            payload["heldFor"] = json!(crate::orc::asks::BY);
                        }
                        event(tx, "REQUIREMENTS.RUN.WAITING", &row, payload)?;
                        if !held {
                            if !automated && !late {
                                // Once this question is shown to the person, it stays the
                                // person's across automation-level raises and restarts; nothing
                                // about "shown" is sent to the server.
                                crate::inputs::keep(
                                    tx,
                                    PERSON_ONLY_WAIT_SCOPE,
                                    &row.run_id,
                                    &json!(wait_id),
                                )?;
                                let chat_note = if row.stage == APPROVE {
                                    note.clone()
                                } else if let Some(wait_ref) = row.wait.as_ref() {
                                    crate::orc::asks::format_wait_chat_note(&note, wait_ref, true)
                                } else {
                                    note.clone()
                                };
                                let shown_msg_id = thread_note(tx, &row, &chat_note, &now)?;
                                if let Some(mid) = shown_msg_id.as_deref() {
                                    let doc_sha = (row.stage == APPROVE)
                                        .then(|| current_document_sha256(&data))
                                        .flatten();
                                    crate::orc::asks::record_wait_shown(
                                        tx,
                                        crate::orc::asks::REQUIREMENTS,
                                        &row.run_id,
                                        &wait_id,
                                        &row.project_id,
                                        mid,
                                        doc_sha.as_deref(),
                                    )?;
                                }
                                crate::engine::set_stage_waiting_on_person(
                                    tx,
                                    row.work_workflow_id.as_deref(),
                                    true,
                                    "requirements",
                                )?;
                            } else {
                                let _ = thread_note(tx, &row, &note, &now)?;
                            }
                        }
                    }
                    if late {
                        // Stage the late-message rewrite until the server accepts `RESPOND`:
                        // if the server refuses it, `unwritten` and the rewrite budget remain
                        // intact so the unchanged document cannot be auto-approved.
                        let pending = PendingAutoAnswer {
                            wait_id: wait_id.clone(),
                            answer_round: None,
                            assumed: Vec::new(),
                            change_text: None,
                            change_author: None,
                            person_words: None,
                            late_rewrite_count: Some(late_used + 1),
                        };
                        crate::inputs::keep(
                            tx,
                            PENDING_AUTO_ANSWER_SCOPE,
                            run_id,
                            &json!(pending),
                        )?;
                        row.phase = phase::RESPOND.into();
                        row.pending_choice = Some(policy::CHOICE_CHANGE.into());
                        row.choice_at_ms = Some(now_ms);
                        row.answered_by = Some("late_answer".into());
                        // Nobody clicked the approval card: no person's wait to count, and
                        // no computer answered it.
                        row.answered_on_device_id = None;
                        event(tx, "REQUIREMENTS.RUN.ANSWERED", &row, json!({"waitId": wait_id, "choice": policy::CHOICE_CHANGE, "answeredBy": "late_answer", "answers": 0, "late": true}))?;
                    }
                    if automated {
                        row.phase = phase::RESPOND.into();
                        row.pending_choice = Some(policy::CHOICE_APPROVE.into());
                        row.choice_at_ms = Some(now_ms);
                        row.answered_by = Some(crate::orc::asks::BY.into());
                        // No computer answered this round; an earlier person's device is stale.
                        row.answered_on_device_id = None;
                        event(
                            tx,
                            "REQUIREMENTS.RUN.ANSWERED",
                            &row,
                            json!({
                                "waitId": wait_id,
                                "choice": policy::CHOICE_APPROVE,
                                "answeredBy": crate::orc::asks::BY,
                                "answers": 0
                            }),
                        )?;
                    }
                }
                ReqDecision::Complete { document, assumed, next_workflow_id } => {
                    if prev_phase == phase::RESPOND {
                        apply_pending_auto_answer(tx, run_id, &mut data)?;
                    }
                    let local = data.document.as_deref().map(|d| stages::sha256_hex(d.as_bytes()));
                    let matches = match (&document, &local) {
                        (Some(sent), Some(local)) => sent.sha256 == *local,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    row.phase = phase::DONE.into();
                    row.waiting_for = "none".into();
                    row.wait = None;
                    if matches {
                        row.status = status::COMPLETED.into();
                        row.outcome_code = Some("approved".into());
                        row.assumed |= assumed;
                        row.next_workflow_id = next_workflow_id;
                        row.document_sha256 = local;
                        if let Some(work) = row.work_workflow_id.clone() {
                            release_work(tx, &row, &work, &now)?;
                            after = WorkAfter::Release(work);
                        }
                        event(tx, "REQUIREMENTS.RUN.COMPLETED", &row, json!({"assumed": row.assumed, "causeUnknown": row.cause_unknown, "documentSha256": row.document_sha256, "nextWorkflowId": row.next_workflow_id}))?;
                        thread_note(tx, &row, "Requirements approved. Planning follows them.", &now)?;
                    } else {
                        row.status = status::HALTED.into();
                        row.outcome_code = Some("document_mismatch".into());
                        if let Some(work) = row.work_workflow_id.clone() {
                            after = WorkAfter::Cancel(work, "The approved requirements do not match this computer's copy.");
                        }
                        event(tx, "REQUIREMENTS.RUN.HALTED", &row, json!({"code": "document_mismatch"}))?;
                    }
                }
                ReqDecision::Escalate { reason_code, .. } => {
                    crate::inputs::forget(tx, PENDING_AUTO_ANSWER_SCOPE, run_id)?;
                    // Never cancel parent work on requirements escalation. If a remote engine
                    // returned Escalate, continue locally so the person is asked concretely or
                    // given a requirements draft to approve/revise.
                    if row.engine != "local" {
                        row.engine = "local".into();
                        row.remote_run_id = None;
                        row.phase = phase::START.into();
                        row.bookmark_token = None;
                        row.waiting_for = "none".into();
                        row.wait = None;
                        row.pending_receipt = None;
                        row.pending_choice = None;
                        row.outcome_code = None;
                    } else {
                        row.status = status::ESCALATED.into();
                        row.phase = phase::DONE.into();
                        row.waiting_for = "none".into();
                        row.wait = None;
                        row.outcome_code = Some(reason_code.clone());
                        event(tx, "REQUIREMENTS.RUN.ESCALATED", &row, json!({"code": reason_code}))?;
                    }
                }
                ReqDecision::Halt { code, .. } => {
                    crate::inputs::forget(tx, PENDING_AUTO_ANSWER_SCOPE, run_id)?;
                    let cancelled = code == "cancelled";
                    if cancelled {
                        row.status = status::CANCELLED.into();
                        row.phase = phase::DONE.into();
                        row.waiting_for = "none".into();
                        row.wait = None;
                        row.outcome_code = Some(code.clone());
                        if let Some(work) = row.work_workflow_id.clone() {
                            after = WorkAfter::Cancel(work, "The requirements run was cancelled.");
                        }
                        event(tx, "REQUIREMENTS.RUN.CANCELLED", &row, json!({"code": code}))?;
                    } else if row.engine != "local"
                        && !matches!(
                            code.as_str(),
                            "workflow_not_available" | "client_update_required"
                        )
                    {
                        // A remote step/wait halt never cancels parent work: continue locally.
                        row.engine = "local".into();
                        row.remote_run_id = None;
                        row.phase = phase::START.into();
                        row.bookmark_token = None;
                        row.waiting_for = "none".into();
                        row.wait = None;
                        row.pending_receipt = None;
                        row.pending_choice = None;
                        row.outcome_code = None;
                    } else {
                        row.status = status::HALTED.into();
                        row.phase = phase::DONE.into();
                        row.waiting_for = "none".into();
                        row.wait = None;
                        row.outcome_code = Some(code.clone());
                        if code == "workflow_not_available" {
                            row.last_error = Some(crate::inputs::WORKFLOW_NOT_AVAILABLE_MESSAGE.into());
                            store::set_last_error_code(
                                tx,
                                run_id,
                                Some(crate::inputs::WORKFLOW_NOT_AVAILABLE),
                            )?;
                        } else if code == "client_update_required" {
                            row.last_error =
                                Some(crate::inputs::CLIENT_UPDATE_REQUIRED_MESSAGE.into());
                            store::set_last_error_code(
                                tx,
                                run_id,
                                Some(crate::inputs::CLIENT_UPDATE_REQUIRED),
                            )?;
                        }
                        event(tx, "REQUIREMENTS.RUN.HALTED", &row, json!({"code": code}))?;
                    }
                }
            }
            store::save(tx, &row)?;
            store::save_data(tx, run_id, &data)?;
            Ok(after)
        })?;
        lock(&self.update_wait_tried).remove(run_id);
        self.requirements_after(after);
        Ok(())
    }

    pub(crate) fn cancel_halted_requirements_remote(
        &self,
        run_id: &str,
        engine: &str,
        token: &str,
    ) {
        self.requirements_after(WorkAfter::CancelRemote(
            run_id.to_owned(),
            engine.to_owned(),
            token.to_owned(),
        ));
    }

    fn requirements_after(&self, after: WorkAfter) {
        match after {
            WorkAfter::Nothing => {}
            WorkAfter::Release(work) => {
                // Cancellation stops the investigation in workflow_cancel. Approval also
                // releases the brief immediately, even when the reading is still in flight.
                self.cfg
                    .ports
                    .agent
                    .cancel(&crate::fast_path::investigation::turn_key(&work));
                if self.has_kicker() {
                    self.kick(&work);
                } else if let Err(e) = self.drive(&work) {
                    tracing::warn!(workflow_id = %work, error = %e, "released work failed to drive");
                }
            }
            WorkAfter::CancelRemote(run_id, engine, _token) => {
                // See `remote_cancel`: one sender per run, until the server confirms the end.
                let unconfirmed = || {
                    self.read(|c| store::load(c, &run_id)).ok().and_then(|row| {
                        (row.status != status::ACTIVE)
                            .then_some(row.bookmark_token)
                            .flatten()
                    })
                };
                let send = |token: &str| {
                    match self
                        .requirements_backend(&engine)
                        .and_then(|b| b.cancel(token))
                    {
                        // The run's end: `halt` for this cancel, or how it had already ended.
                        Ok(a) if a.decision.is_terminal() => {
                            if let Err(e) = self.tx(|tx| store::forget_token(tx, &run_id, token)) {
                                tracing::warn!(run_id = %run_id, error = %e, "could not record the server's end");
                            }
                        }
                        Ok(_) => tracing::warn!(
                            run_id = %run_id,
                            "the server did not end a cancelled run; trying again on resume"
                        ),
                        Err(e) => tracing::warn!(
                            run_id = %run_id,
                            code = e.stable_code().unwrap_or("unknown"),
                            "could not end a cancelled run on the server; trying again on resume"
                        ),
                    }
                };
                crate::remote_cancel::send_cancel(
                    &self.requirements_cancels_in_flight,
                    &run_id,
                    unconfirmed,
                    send,
                );
            }
            WorkAfter::Cancel(work, reason) => {
                match self.workflow_cancel(
                    json!({"workflow_id": work, "reason": reason}),
                    "requirements",
                ) {
                    Ok(_) => {}
                    Err(e) if e.stable_code() == Some("WORKFLOW.STATE.TERMINAL") => {}
                    Err(e) => {
                        tracing::warn!(workflow_id = %work, error = %e, "gated work cancel failed")
                    }
                }
            }
        }
    }

    /// `requirements.list`: ongoing (or all) requirements runs across projects.
    pub fn requirements_list(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let limit = p.limit.unwrap_or(50).clamp(1, 200);
        self.read(|c| {
            let open_only = p.open_only.unwrap_or(true);
            let mut rows = store::list(
                c,
                p.project_id.as_deref(),
                p.thread_id.as_deref(),
                open_only,
                limit,
            )?;
            // A run that ended while a chat message was held stays listed until the person
            // says where the message goes: it is never dropped.
            if open_only {
                rows.extend(store::ended_with_held(
                    c,
                    p.project_id.as_deref(),
                    p.thread_id.as_deref(),
                    limit,
                )?);
            }
            let runs = rows
                .iter()
                .map(|r| view(c, r))
                .collect::<Result<Vec<_>>>()?;
            Ok(json!({"runs": runs}))
        })
    }

    /// `requirements.get`: one run with its local questions, answers and document (for this
    /// computer's own UI only).
    pub fn requirements_get(&self, raw: Value) -> Result<Value> {
        let p: RunRef = parse(raw)?;
        self.read(|c| {
            let row = store::load(c, &p.run_id)?;
            let data = store::data(c, &p.run_id)?;
            let mut v = view(c, &row)?;
            v["questions"] = json!(data.questions);
            v["answers"] = json!(data.answers);
            v["document"] = json!(data.document);
            v["assumption_reason"] = json!(data.assumption_reason);
            v["assumptions"] = json!(data.assumed);
            let mut held = data.held_message.clone().unwrap_or_else(|| json!([]));
            for m in held.as_array_mut().into_iter().flatten() {
                // Tamma's question is open until a later message of the person reaches Tamma.
                if m["tamma_asked"] == true {
                    let id = m["message_id"].as_str().unwrap_or_default();
                    m["tamma_asked"] = json!(!tamma_replied_after(c, &row.project_id, id)?);
                }
            }
            v["held_messages"] = held;
            Ok(v)
        })
    }

    /// `requirements.respond`: the person's answer at a wait (`answer` with answers or a note,
    /// `proceed`, `escalate`, `approve`, or `change` with the change).
    pub fn requirements_respond(&self, raw: Value, principal: &str) -> Result<Value> {
        let normalized = raw.clone();
        let p: RespondParams = parse(raw)?;
        if is_agent_principal(principal) {
            return Err(WorkflowError::invalid(
                "Only the person can answer Tamma's requirements questions.",
            ));
        }
        let answers: Vec<Answer> = p
            .answers
            .iter()
            .map(|a| Answer {
                question_id: a.question_id.clone(),
                answer: clip(&a.answer, MAX_ANSWER_CHARS),
            })
            .filter(|a| !a.answer.is_empty())
            .collect();
        let note = p
            .note
            .as_deref()
            .map(|n| clip(n, MAX_ANSWER_CHARS))
            .filter(|n| !n.is_empty());
        let change = p
            .change
            .as_deref()
            .map(|n| clip(n, MAX_ANSWER_CHARS))
            .filter(|n| !n.is_empty());
        let (response, replayed) = self.requirements_answer(
            &p.run_id,
            &p.wait_id,
            AnswerInput {
                choice: &p.choice,
                answers,
                note,
                change,
                by: "person",
                on_device: self.device_of(principal),
                command_id: p.command_id.as_deref(),
                person_message_id: None,
                held: None,
                receipt: Some(("requirements.respond", &normalized)),
                automated_only: false,
                assumptions: Vec::new(),
            },
        )?;
        if replayed {
            return Ok(response);
        }
        self.kick_requirements(&p.run_id);
        if self.has_kicker() {
            return Ok(response);
        }
        let latest = self.read(|c| view(c, &store::load(c, &p.run_id)?))?;
        if let Some(cid) = &p.command_id {
            self.tx(|tx| {
                tx.execute(
                    "UPDATE receipts SET response = ?3 WHERE scope = ?1 AND command_id = ?2",
                    params!["requirements.respond", cid, serde_json::to_string(&latest)?],
                )?;
                Ok(())
            })?;
        }
        Ok(latest)
    }

    /// `workflow.answer` at a requirements wait: the Orchestrator's answers, approval or
    /// change, recorded as given `by` it ([`crate::orc::asks`]). The run then goes on.
    pub(crate) fn requirements_answer_by(
        &self,
        run_id: &str,
        wait_id: &str,
        choice: &str,
        args: &Value,
        note: Option<String>,
        by: &str,
    ) -> Result<Value> {
        let OrcAnswer {
            answers,
            note,
            change,
            assumptions,
        } = parse_orc_req_answer_fields(choice, args, note)?;
        let (response, _) = self.requirements_answer(
            run_id,
            wait_id,
            AnswerInput {
                choice,
                answers,
                note,
                change,
                by,
                on_device: None,
                command_id: None,
                person_message_id: None,
                held: None,
                receipt: None,
                automated_only: true,
                assumptions,
            },
        )?;
        self.kick_requirements(run_id);
        Ok(response)
    }

    /// `workflow.answer` at a requirements wait forwarding the person's own chat reply
    /// (`person_message_id`): verified atomically against `orc_messages` (and exact document
    /// hash on approval) inside the answer transaction, recorded with `answeredBy: "person"`
    /// and `messageId`.
    pub(crate) fn requirements_answer_from_person_chat(
        &self,
        run_id: &str,
        wait_id: &str,
        choice: &str,
        args: &Value,
        note: Option<String>,
        person_message_id: &str,
    ) -> Result<(Value, String)> {
        let OrcAnswer {
            answers,
            note,
            change,
            assumptions,
        } = parse_orc_req_answer_fields(choice, args, note)?;
        let (response, _, person_words) = self.requirements_answer_with_words(
            run_id,
            wait_id,
            AnswerInput {
                choice,
                answers,
                note,
                change,
                by: crate::orc::asks::PERSON,
                on_device: None,
                command_id: Some(person_message_id),
                person_message_id: Some(person_message_id),
                held: None,
                receipt: None,
                automated_only: false,
                assumptions,
            },
        )?;
        self.kick_requirements(run_id);
        Ok((response, person_words.unwrap_or_default()))
    }

    /// Holds a fresh wait of the Orchestrator's run for the Orchestrator
    /// ([`crate::orc::asks`]). Returns whether it is held.
    fn hold_requirements_wait(
        &self,
        tx: &Connection,
        row: &RequirementsRunRow,
        note: &str,
        now: &str,
    ) -> Result<bool> {
        let Some(wait) = row.wait.as_ref() else {
            return Ok(false);
        };
        let Some(wf) =
            crate::orc::asks::mediating_run(tx, self.has_waker(), row.work_workflow_id.as_deref())?
        else {
            return Ok(false);
        };
        let questions: Vec<Value> = wait
            .questions
            .iter()
            .map(|q| json!({"id": q.id, "text": q.text, "options": q.options}))
            .collect();
        let draft_document = (row.stage == APPROVE)
            .then(|| store::data(tx, &row.run_id).ok().and_then(|d| d.document))
            .flatten();
        let message_id = crate::orc::asks::hold(
            tx,
            &wf,
            &crate::orc::asks::Ask {
                kind: crate::orc::asks::REQUIREMENTS,
                id: &row.run_id,
                wait_id: &wait.wait_id,
                run_id: &row.run_id,
                flow: "requirements",
                stage: &row.stage,
                reason: Some(wait.kind.as_str()),
                question: &wait.question,
                questions: Value::Array(questions),
                options: wait.options.iter().map(|o| o.id.clone()).collect(),
                note,
                task: Value::Null,
                draft_document: draft_document.as_deref(),
                card_only: false,
            },
            now,
        )?;
        self.queue_ask_wake(&wf.project_id, &message_id);
        Ok(true)
    }

    /// Records an answer and moves the run to `respond` (the caller then drives it).
    /// `answer.command_id` names the command or chat message that answers: a retry of the
    /// same one is a replay, any other answer to a wait already answered is refused.
    /// `answer.held` is a held chat message this answer consumes (in the same transaction).
    fn requirements_answer(
        &self,
        run_id: &str,
        wait_id: &str,
        answer: AnswerInput<'_>,
    ) -> Result<(Value, bool)> {
        let (response, replayed, _) =
            self.requirements_answer_with_words(run_id, wait_id, answer)?;
        Ok((response, replayed))
    }

    fn requirements_answer_with_words(
        &self,
        run_id: &str,
        wait_id: &str,
        answer: AnswerInput<'_>,
    ) -> Result<(Value, bool, Option<String>)> {
        let AnswerInput {
            choice,
            mut answers,
            note,
            change,
            by,
            on_device,
            command_id,
            person_message_id,
            held,
            receipt,
            automated_only,
            assumptions,
        } = answer;
        let choice = choice.trim().to_ascii_lowercase();
        let now_ms = self.now_ms();
        self.tx(|tx| {
            let receipt_entry = match (receipt, command_id) {
                (Some((scope, normalized)), Some(cid)) => {
                    let (digest, previous) = receipt_lookup(tx, scope, cid, normalized)?;
                    if let Some(mut prev) = previous {
                        if prev.get("status").is_none() || prev.get("phase").is_none() {
                            let stored_run_id = prev["run_id"].as_str().unwrap_or(run_id);
                            prev = view(tx, &store::load(tx, stored_run_id)?)?;
                        }
                        prev["replayed"] = json!(true);
                        return Ok((prev, true, None));
                    }
                    Some((scope, cid, digest))
                }
                _ => None,
            };
            let mut row = store::load(tx, run_id)?;
            let wait = row
                .wait
                .clone()
                .filter(|w| w.wait_id == wait_id && row.status == status::ACTIVE);
            let Some(wait) = wait else {
                return Err(WorkflowError::conflict(
                    "Tamma is no longer waiting for this answer.",
                ));
            };
            if row.phase == phase::RESPOND {
                if command_id.is_some() && row.choice_command_id.as_deref() == command_id {
                    let mut v = view(tx, &row)?;
                    v["replayed"] = json!(true);
                    return Ok((v, true, None));
                }
                return Err(WorkflowError::conflict(
                    "This question was already answered.",
                ));
            }
            if row.phase != phase::HUMAN {
                return Err(WorkflowError::conflict(
                    "Tamma is no longer waiting for this answer.",
                ));
            }
            if !wait.options.iter().any(|o| o.id == choice) {
                return Err(WorkflowError::invalid("That is not one of the choices."));
            }
            if by != crate::orc::asks::PERSON && !super::auto_answer_allowed(&wait, &choice) {
                return Err(WorkflowError::invalid(
                    "Only the person can give this answer: Tamma AI marked other choices for the Orchestrator.",
                ));
            }
            let mut data = store::data(tx, run_id)?;
            if (automated_only || person_message_id.is_some()) && choice == policy::CHOICE_PROCEED {
                return Err(WorkflowError::invalid(
                    "Only the person can skip the requirements questions on the card.",
                ));
            }
            // Who gave this answer's words: the person's are theirs (on the card, or a chat
            // message of theirs passed on with `person_message_id`); anything else is Tamma's
            // assumption, kept with its author. An approval it may change existing behaviour
            // for stays with the person (`approval_on_assumptions`, checked below).
            let tamma_by = (by != crate::orc::asks::PERSON).then(|| by.to_owned());
            if tamma_by.is_some() && !answers.is_empty() {
                return Err(WorkflowError::invalid(NOT_THE_PERSONS_ANSWER));
            }
            let rounds = choice == policy::CHOICE_ANSWER || choice == "retry";
            let author = tamma_by.as_deref().unwrap_or(crate::orc::asks::BY);
            // An approval is the person's to give over what is written: Tamma's assumptions
            // go in before it (with an answer or a change), never beside it.
            if choice == policy::CHOICE_APPROVE && !assumptions.is_empty() {
                return Err(WorkflowError::invalid(
                    "An approval takes no assumptions: name them with an answer or a change, so the person sees them before approving.",
                ));
            }
            let unknown_ask = |e: &super::assumed::Entry| match e {
                super::assumed::Entry::Named(a) => a
                    .ask_id
                    .as_deref()
                    .is_some_and(|q| !wait.questions.iter().any(|w| w.id == q)),
                super::assumed::Entry::Unknown(_) => false,
            };
            if assumptions.iter().any(unknown_ask) {
                return Err(WorkflowError::invalid(
                    "An assumption names an ask_id that is not one of the open questions.",
                ));
            }
            let initial_assumed: Vec<super::assumed::Assumed> = assumptions
                .into_iter()
                .map(|e| super::assumed::Assumed::of_entry(e, author, "assumptions"))
                .collect();
            // Tamma's choice for a question it was asked is its answer to it, as Tamma's.
            let tamma_answers: Vec<Answer> = initial_assumed
                .iter()
                .filter(|_| rounds)
                .filter_map(|a| {
                    Some(Answer {
                        question_id: a.ask_id.clone()?,
                        answer: clip(&a.chose, MAX_ANSWER_CHARS),
                    })
                })
                .collect();
            if tamma_by.is_none() {
                data.assumed.extend(initial_assumed.clone());
            }
            if automated_only && choice == policy::CHOICE_APPROVE {
                match evaluate_approval_policy(tx, &row, &data, &wait)? {
                    Ok(d) if is_automated_threshold(&d) => {}
                    Ok(_) => {
                        return Err(WorkflowError::invalid(
                            "Only the person can decide this: their settings keep it for them. Give them the question with workflow.ask_person.",
                        ));
                    }
                    Err(ApprovalBlock::Unwritten) => {
                        return Err(WorkflowError::invalid(
                            "A message arrived while the requirements were written, so only the person can approve them.",
                        ));
                    }
                    Err(ApprovalBlock::AssumptionsOrOpenPoints) => {
                        return Err(WorkflowError::invalid(
                            "These requirements state assumptions or leave open points, so only the person can approve them.",
                        ));
                    }
                    Err(ApprovalBlock::NoActionKey) => {
                        return Err(WorkflowError::invalid(
                            "This approval names no action key, so only the person can approve it.",
                        ));
                    }
                }
            }
            if choice == policy::CHOICE_ANSWER
                && answers.is_empty()
                && tamma_answers.is_empty()
                && note.is_none()
            {
                return Err(WorkflowError::invalid("Answer at least one question."));
            }
            if choice == policy::CHOICE_CHANGE && change.is_none() {
                return Err(WorkflowError::invalid("Say what to change."));
            }
            if answers
                .iter()
                .any(|a| !wait.questions.iter().any(|q| q.id == a.question_id))
            {
                return Err(WorkflowError::invalid(
                    "An answer names an unknown question.",
                ));
            }
            if by != crate::orc::asks::PERSON
                && person_message_id.is_none()
                && is_person_only_wait(tx, run_id, wait_id)?
            {
                return Err(WorkflowError::invalid(
                    "Only the person can give this answer: this question was already shown to the person.",
                ));
            }
            if automated_only
                && row.stage == ASK
                && (choice == policy::CHOICE_ANSWER || choice == policy::CHOICE_PROCEED)
            {
                crate::orc::asks::person_only(tx, crate::policy::RESOLVE_AMBIGUITY_ACTION_KEY)?;
            }
            let mut person_words = None;
            let mut person_receipt = None;
            if let Some(msg_id) = person_message_id {
                let (intent, required_doc_sha) =
                    if row.stage == APPROVE && choice == policy::CHOICE_APPROVE {
                        let sha = current_document_sha256(&data).ok_or_else(|| {
                            WorkflowError::invalid(
                                "The requirements document is missing, so it cannot be approved from chat.",
                            )
                        })?;
                        (crate::orc::asks::PersonReplyIntent::RequirementsApprove, Some(sha))
                    } else {
                        (crate::orc::asks::PersonReplyIntent::Answer, None)
                    };
                let reply = crate::orc::asks::verify_and_consume_person_reply(
                    tx,
                    crate::orc::asks::REQUIREMENTS,
                    run_id,
                    wait_id,
                    &choice,
                    &row.project_id,
                    msg_id,
                    intent,
                    required_doc_sha.as_deref(),
                )?;
                person_receipt = Some(reply.receipt);
                // Their exact recorded words (requirements data stays on this computer), up to
                // what an answer keeps.
                let words = clip(&reply.words, MAX_ANSWER_CHARS);
                // One message is one answer: it cannot settle several questions at once.
                if answers.len() > 1 {
                    return Err(WorkflowError::invalid(NOT_THE_PERSONS_ANSWER));
                }
                // What is passed on as the person's answer must be their words: the whole
                // option they picked or their whole message, kept as they wrote it.
                let options = |q: &str| -> Vec<String> {
                    wait.questions
                        .iter()
                        .filter(|w| w.id == q)
                        .flat_map(|w| w.options.iter().cloned())
                        .collect()
                };
                for a in &mut answers {
                    a.answer = super::assumed::persons_answer(
                        &words,
                        &a.answer,
                        &options(&a.question_id),
                    )
                    .ok_or_else(|| WorkflowError::invalid(NOT_THE_PERSONS_ANSWER))?;
                }
                person_words = Some(words);
            } else if by == crate::orc::asks::PERSON {
                if let Some(cid) = command_id {
                    crate::orc::asks::consume_person_message_if_chat(
                        tx,
                        crate::orc::asks::REQUIREMENTS,
                        run_id,
                        wait_id,
                        &choice,
                        &row.project_id,
                        cid,
                    )?;
                }
            }
            let approve_note = note.clone();
            let count = answers.len() + tamma_answers.len() + usize::from(note.is_some());
            // The free text the Orchestrator gives (a note, a change) is its own: also when it
            // passes on a message of the person's, unless that message says it. Then the
            // person's text is their message's own words, and the Orchestrator's is its
            // assumption, which keeps the approval with the person.
            // Only the person's whole message is theirs: an excerpt can say the opposite.
            let theirs = |t: &str| {
                person_words
                    .as_deref()
                    .is_some_and(|w| super::assumed::whole_message(w, t))
            };
            let tammas = |t: Option<&str>| {
                t.filter(|t| tamma_by.is_some() || (person_message_id.is_some() && !theirs(t)))
                    .map(str::to_owned)
            };
            let tamma_note = tammas(note.as_deref()).filter(|_| rounds);
            let tamma_change = tammas(change.as_deref()).is_some();
            // Tamma answering questions of the round, whoever passes it on, is resolving the
            // ambiguity itself: only where the person's settings let it.
            if row.stage == ASK && (!tamma_answers.is_empty() || tamma_note.is_some()) {
                crate::orc::asks::person_only(tx, crate::policy::RESOLVE_AMBIGUITY_ACTION_KEY)?;
            }
            // A message passed on is kept whole as the person's note whenever what was passed
            // on beside it is not that whole message (an option they picked by its number,
            // Tamma's note). It is their reply to the round only when it is the note itself,
            // with no answers: beside answers, or Tamma's note, it informs the document and
            // settles only the questions answered (they may have answered one of two).
            // The round's questions: those the wait shows and those kept for its round (a reply
            // to the round settles every kept one, `approved_requirements`), so a note settles a
            // question only when the round has exactly one.
            let round_prefix = format!("r{}q", row.round);
            let mut round_questions: Vec<ReqQuestion> = wait.questions.clone();
            for q in &data.questions {
                if q.id.starts_with(&round_prefix) && !round_questions.iter().any(|w| w.id == q.id) {
                    round_questions.push(q.clone());
                }
            }
            let one_question = round_questions.len() == 1;
            let several = round_questions.len() > 1;
            let (person_note, informs_only) = match (&tamma_by, &person_words) {
                (Some(_), _) => (None, false),
                (None, Some(words)) => {
                    // A reply to a round of several questions answers none of them.
                    let reply =
                        answers.is_empty() && one_question && note.as_deref().is_some_and(theirs);
                    // Their message is kept whole unless what was passed on is that whole
                    // message as their answers; passed on with only Tamma's assumptions it
                    // informs the document as theirs, beside Tamma's choices.
                    let kept = note.is_some()
                        || answers.is_empty()
                        || answers.iter().any(|a| !theirs(&a.answer));
                    (kept.then(|| words.clone()), !reply)
                }
                // The person's own note (on the card, or their chat message routed here) to a
                // round of several questions settles none of them: it informs the document,
                // and alone it answers one only when it is the whole option of exactly that one.
                (None, None) => match note {
                    Some(n) if rounds && several && !answers.is_empty() => (Some(n), true),
                    Some(n) if rounds && several => {
                        // Each question's options the note reads as: one question (one the
                        // wait shows) with one such option is its answer; two options alike
                        // are no pick.
                        let picks: Vec<(&str, Vec<&str>)> = round_questions
                            .iter()
                            .map(|q| {
                                let alike: Vec<&str> = q
                                    .options
                                    .iter()
                                    .filter(|o| super::assumed::picks_option(&n, o))
                                    .map(String::as_str)
                                    .collect();
                                (q.id.as_str(), alike)
                            })
                            .filter(|(_, alike)| !alike.is_empty())
                            .collect();
                        match picks.as_slice() {
                            [(question, alike)]
                                if alike.len() == 1
                                    && wait.questions.iter().any(|w| w.id == *question) =>
                            {
                                let option = alike[0];
                                answers.push(Answer {
                                    question_id: (*question).to_owned(),
                                    answer: option.to_owned(),
                                });
                                (None, false)
                            }
                            _ => (Some(n), true),
                        }
                    }
                    note => (note, false),
                },
            };
            let mut assumed = if tamma_by.is_some() {
                initial_assumed
            } else {
                Vec::new()
            };
            let tamma = |from: &str, chose: &str| super::assumed::Assumed {
                about: String::new(),
                chose: chose.to_owned(),
                keeps_existing: None,
                why: None,
                ask_id: None,
                changes: None,
                by: author.to_owned(),
                from: from.to_owned(),
            };
            if rounds && (!answers.is_empty() || person_note.is_some()) {
                data.answers.push(AnswerRound {
                    round: row.round,
                    answers,
                    informs_only: informs_only && person_note.is_some(),
                    note: person_note,
                    by: Some(crate::orc::asks::PERSON.to_owned()),
                    passed_on: person_words.is_some(),
                    ..AnswerRound::default()
                });
            }
            if let Some(n) = &tamma_note {
                assumed.push(tamma("note", n));
            }
            let staged_answer_round = if !tamma_answers.is_empty() || tamma_note.is_some() {
                let r = AnswerRound {
                    round: row.round,
                    answers: tamma_answers,
                    note: tamma_note,
                    by: Some(author.to_owned()),
                    ..AnswerRound::default()
                };
                if tamma_by.is_some() {
                    Some(r)
                } else {
                    data.answers.push(r);
                    None
                }
            } else {
                None
            };
            // When the person approves requirements that carry `## Open points` with a note on the
            // card that answers them, record ONLY the points that text actually addresses so
            // unanswered points stay open.
            if row.stage == APPROVE
                && choice == policy::CHOICE_APPROVE
                && !automated_only
                && crate::open_points::may_answer(by)
            {
                // A chat approval is an exact phrase only (see `crate::orc::asks`): it answers
                // no open point. The person's note on the card can.
                let answer_text = approve_note
                    .as_deref()
                    .filter(|_| person_words.is_none())
                    .map(str::trim)
                    .filter(|s| is_substantive_open_point_answer(s));
                if let (Some(work_id), Some(doc), Some(ans)) = (
                    row.work_workflow_id.as_deref(),
                    data.document.as_deref(),
                    answer_text,
                ) {
                    let open = stages::open_points(doc);
                    let pairs = settled_open_points_from_reply(&open, ans);
                    if !pairs.is_empty() {
                        crate::open_points::record_settled_points(tx, work_id, &pairs)?;
                    }
                }
            }
            let mut staged_change_text: Option<String> = None;
            let mut staged_change_author: Option<String> = None;
            if let Some(text) = change.as_deref().filter(|_| choice == policy::CHOICE_CHANGE) {
                // The person's change as they wrote it: the whole message passed on, or the
                // card's. Tamma's in its own words.
                let text = if tamma_change {
                    text
                } else {
                    person_words.as_deref().unwrap_or(text)
                };
                if tamma_by.is_some() && tamma_change {
                    let mut e = tamma("change", text);
                    e.keeps_existing = Some(false);
                    assumed.push(e);
                    staged_change_text = Some(text.to_owned());
                    staged_change_author = Some(author.to_owned());
                } else {
                    let mut all = changes(tx, run_id)?;
                    if tamma_change {
                        // The person's message, when one was passed on, is theirs.
                        if let Some(words) = &person_words {
                            all.push(KeptChange::Authored {
                                text: words.clone(),
                                by: Some(crate::orc::asks::PERSON.to_owned()),
                            });
                        }
                        all.push(KeptChange::Authored {
                            text: text.to_owned(),
                            by: Some(author.to_owned()),
                        });
                        // A change to the written requirements changes them, whether or not
                        // its author named other assumptions.
                        let mut e = tamma("change", text);
                        e.keeps_existing = Some(false);
                        assumed.push(e);
                        data.change_by = Some(author.to_owned());
                    } else {
                        all.push(KeptChange::Authored {
                            text: text.to_owned(),
                            by: Some(crate::orc::asks::PERSON.to_owned()),
                        });
                        data.change_by = Some(crate::orc::asks::PERSON.to_owned());
                        // The person's own change settles what of Tamma's keeps existing
                        // behaviour; the rest stays until they approve it.
                        super::assumed::after_persons_change(&mut data.assumed);
                    }
                    crate::inputs::keep(tx, CHANGES_SCOPE, run_id, &json!(all))?;
                    data.change_request = Some(text.to_owned());
                }
            }
            if tamma_by.is_some() {
                // Stage automatic answers/assumptions/changes until the server accepts `RESPOND`.
                let pending = PendingAutoAnswer {
                    wait_id: wait_id.to_owned(),
                    answer_round: staged_answer_round,
                    assumed,
                    change_text: staged_change_text,
                    change_author: staged_change_author,
                    person_words: person_words.clone(),
                    late_rewrite_count: None,
                };
                crate::inputs::keep(tx, PENDING_AUTO_ANSWER_SCOPE, run_id, &json!(pending))?;
            } else {
                data.assumed.extend(assumed);
            }
            if let Some(message_id) = held {
                take_held(&mut data, message_id);
            }
            row.phase = phase::RESPOND.into();
            row.pending_choice = Some(choice.clone());
            row.choice_at_ms = Some(now_ms);
            row.choice_command_id = command_id.map(str::to_owned);
            row.answered_by = Some(by.into());
            row.answered_on_device_id.clone_from(&on_device);
            row.updated_at_ms = now_ms;
            let was_awaiting_person = crate::orc::asks::awaiting_person(
                tx,
                crate::orc::asks::REQUIREMENTS,
                run_id,
                wait_id,
            )?;
            crate::orc::asks::settled(tx, crate::orc::asks::REQUIREMENTS, run_id)?;
            store::save(tx, &row)?;
            store::save_data(tx, run_id, &data)?;
            let mut answered_payload = json!({"waitId": wait_id, "choice": choice, "answeredBy": by,
                   "answeredOnDeviceId": on_device, "answers": count});
            if let Some(msg_id) = person_message_id {
                answered_payload["messageId"] = json!(msg_id);
            }
            event(tx, "REQUIREMENTS.RUN.ANSWERED", &row, answered_payload)?;
            if was_awaiting_person {
                crate::engine::set_stage_waiting_on_person(
                    tx,
                    row.work_workflow_id.as_deref(),
                    false,
                    "requirements",
                )?;
            }
            let response = view(tx, &row)?;
            if let Some((scope, cid, digest)) = receipt_entry {
                receipt_store(tx, scope, cid, &digest, &response)?;
            }
            Ok((response, false, person_receipt))
        })
    }

    /// `requirements.cancel`: ends the run (and its gated work) cleanly. Idempotent.
    pub fn requirements_cancel(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: RunRef = parse(raw)?;
        let by = if is_agent_principal(principal) {
            "tamma"
        } else {
            "person"
        };
        self.requirements_cancel_run(&p.run_id, by, p.reason.is_some())?;
        self.read(|c| view(c, &store::load(c, &p.run_id)?))
    }

    fn requirements_cancel_run(&self, run_id: &str, by: &str, with_reason: bool) -> Result<()> {
        self.forget_prompt_wait(run_id);
        lock(&self.update_wait_tried).remove(run_id);
        let now_ms = self.now_ms();
        let mut remote = None;
        let after = self.tx(|tx| {
            let mut row = store::load(tx, run_id)?;
            if row.status != status::ACTIVE {
                return Ok(WorkAfter::Nothing);
            }
            // The server ends its run too (`halt: cancelled`), after this commits; the token
            // stays until it confirms (see `WorkAfter::CancelRemote`).
            remote = row
                .bookmark_token
                .clone()
                .filter(|t| !t.is_empty())
                .map(|t| WorkAfter::CancelRemote(row.run_id.clone(), row.engine.clone(), t));
            row.status = status::CANCELLED.into();
            row.phase = phase::DONE.into();
            row.waiting_for = "none".into();
            row.wait = None;
            row.pending_receipt = None;
            row.pending_choice = None;
            row.outcome_code = Some("cancelled".into());
            row.updated_at_ms = now_ms;
            crate::inputs::forget(tx, PENDING_AUTO_ANSWER_SCOPE, run_id)?;
            store::save(tx, &row)?;
            event(
                tx,
                "REQUIREMENTS.RUN.CANCELLED",
                &row,
                json!({"code": "cancelled", "cancelledBy": by, "withReason": with_reason}),
            )?;
            Ok(match row.work_workflow_id.clone() {
                Some(work) => WorkAfter::Cancel(work, "Cancelled while gathering requirements."),
                None => WorkAfter::Nothing,
            })
        })?;
        // Cancel any live turn and recorded processes directly owned by this requirements run
        // (essential for standalone requirements runs where `work_workflow_id` is None).
        self.cfg.ports.agent.cancel(run_id);
        self.stop_left_processes(run_id);
        // A heavy step of this run waiting at the load gate leaves the queue now.
        self.wake_load_gate();
        if let Some(remote) = remote {
            self.requirements_after(remote);
        }
        self.requirements_after(after);
        Ok(())
    }

    /// The work run was cancelled: its open requirements run ends too.
    pub(crate) fn requirements_cancel_for_work(&self, work_id: &str) {
        let open = self
            .read(|c| store::by_work(c, work_id))
            .ok()
            .flatten()
            .filter(|r| r.status == status::ACTIVE);
        if let Some(row) = open {
            if let Err(e) = self.requirements_cancel_run(&row.run_id, "work", false) {
                tracing::warn!(run_id = %row.run_id, error = %e, "requirements cancel failed");
            }
        }
    }

    /// `requirements.resume`: at startup and when a thread opens. Reconciles the local store
    /// with the server's open runs (the server wins on what a run waits for), replays any call
    /// that was in flight, and keeps waiting at the same step: nothing restarts a run.
    pub fn requirements_resume(&self, raw: Value) -> Result<Value> {
        let p: ResumeParams = parse(raw)?;
        self.requirements_settle_pairs(p.project_id.as_deref());
        let open: Vec<RequirementsRunRow> = self.read(|c| {
            store::list(
                c,
                p.project_id.as_deref(),
                p.thread_id.as_deref(),
                true,
                200,
            )
        })?;
        let on_brain: Vec<&RequirementsRunRow> =
            open.iter().filter(|r| r.engine != "local").collect();
        // Cancels that did not reach the server yet (offline, or a token the server had
        // already moved past): send them again, even when nothing here is open any more.
        for r in self.read(store::cancel_pending)? {
            if let Some(token) = r.bookmark_token.clone() {
                self.requirements_after(WorkAfter::CancelRemote(r.run_id, r.engine, token));
            }
        }
        let mut ended = Vec::new();
        if !on_brain.is_empty() {
            let wire_thread = p.thread_id.as_ref().and_then(|_| {
                on_brain
                    .first()
                    .map(|r| r.wire_thread_id.clone())
                    .filter(|_| {
                        on_brain
                            .iter()
                            .all(|r| r.wire_thread_id == on_brain[0].wire_thread_id)
                    })
            });
            let backend = self.requirements_backend("brain");
            let server = backend
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|b| b.active(wire_thread.as_deref()));
            match server {
                Ok(Some(active)) => {
                    let mut missing = Vec::new();
                    for row in on_brain {
                        let found = row
                            .remote_run_id
                            .as_deref()
                            .and_then(|id| active.iter().find(|a| a.remote_run_id == id));
                        match found {
                            Some(a) => self.requirements_reconcile(row, a)?,
                            None if row.remote_run_id.is_some() && row.phase == phase::HUMAN => {
                                missing.push(row);
                            }
                            None => {}
                        }
                    }
                    // A device-wide list is bounded, so a run missing from it may only have
                    // been left out: ask for its own thread before ending anything.
                    for row in missing {
                        let gone = wire_thread.is_some()
                            || matches!(
                                backend.as_ref().map(|b| b.active(Some(&row.wire_thread_id))),
                                Ok(Ok(Some(list))) if !list.iter().any(|a| Some(a.remote_run_id.as_str()) == row.remote_run_id.as_deref())
                            );
                        if gone {
                            ended.push((
                                row.run_id.clone(),
                                row.wait.as_ref().map(|w| w.wait_id.clone()),
                            ));
                        }
                    }
                    // Runs ended here whose server run is still open (a cancel that did not
                    // reach the server): end them there now.
                    for a in &active {
                        let stale = self.read(|c| store::by_remote(c, &a.remote_run_id))?;
                        if let Some(r) = stale.filter(|r| r.status != status::ACTIVE) {
                            if let Some(token) = r.bookmark_token.clone().filter(|t| !t.is_empty())
                            {
                                self.requirements_after(WorkAfter::CancelRemote(
                                    r.run_id, r.engine, token,
                                ));
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    code = e.stable_code().unwrap_or("unknown"),
                    "could not list the server's open runs"
                ),
            }
        }
        let mut gone = Vec::new();
        for (run_id, wait_id) in &ended {
            if self.requirements_end_missing(run_id, wait_id.as_deref())? {
                gone.push(run_id.clone());
            }
        }
        if let Some(run_id) = p.run_id.as_deref() {
            lock(&self.update_wait_tried).remove(run_id);
        }
        for row in &open {
            if gone.contains(&row.run_id) {
                continue;
            }
            // Decide from what is committed now (a reconcile or an answer may have moved it).
            let now = self.read(|c| store::load(c, &row.run_id))?;
            let waiting = now.phase == phase::HUMAN && now.engine != "local";
            if now.status == status::ACTIVE && !waiting {
                if self.read(|c| store::is_row_update_waiting(c, &now))?
                    && !lock(&self.update_wait_tried).insert(row.run_id.clone())
                {
                    continue;
                }
                self.kick_requirements(&row.run_id);
            }
        }
        self.requirements_list(json!({"project_id": p.project_id, "thread_id": p.thread_id}))
    }

    /// The server's view of an open run refreshes what this computer shows for the wait it
    /// holds a token for (the questions, the round). A pending call here is replayed instead,
    /// and a server that moved past the step this computer holds a token for is not adopted
    /// (the token would not continue it): the run says so and the next call settles it.
    fn requirements_reconcile(&self, row: &RequirementsRunRow, a: &super::ActiveRun) -> Result<()> {
        let now_ms = self.now_ms();
        self.tx(|tx| {
            let mut r = store::load(tx, &row.run_id)?;
            if r.status != status::ACTIVE
                || r.phase == phase::RESPOND
                || r.pending_receipt.is_some()
            {
                return Ok(());
            }
            let held = r.wait.as_ref().map(|w| w.wait_id.clone());
            match (a.waiting_for.as_str(), &a.wait) {
                ("human", Some(w))
                    if r.phase == phase::HUMAN && held.as_deref() == Some(w.wait_id.as_str()) =>
                {
                    // The same wait: keep the local directive copy (choices, expiry, this
                    // computer's wording), while refreshing server-owned metadata (`action_key`,
                    // `assumed`).
                    r.stage = a.stage_id.clone();
                    r.round = a.round;
                    let mut data = store::data(tx, &row.run_id)?;
                    let mut data_changed = false;
                    let mut key_mismatch: Option<(String, String, String, String, u8, u8)> = None;
                    if let Some(existing) = r.wait.as_mut() {
                        let cached = existing
                            .action_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|k| !k.is_empty())
                            .map(str::to_owned);
                        let refreshed = w
                            .action_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|k| !k.is_empty())
                            .map(str::to_owned);
                        match (cached, refreshed) {
                            (None, Some(rk)) => {
                                existing.action_key = Some(rk);
                            }
                            (Some(ek), Some(rk)) if !same_action_key(&ek, &rk) => {
                                let cached_t = crate::policy::decide(tx, &ek)?;
                                let refreshed_t = crate::policy::decide(tx, &rk)?;
                                let chosen = if threshold_strictness(&refreshed_t)
                                    > threshold_strictness(&cached_t)
                                {
                                    existing.action_key = Some(rk.clone());
                                    rk.clone()
                                } else {
                                    ek.clone()
                                };
                                key_mismatch = Some((
                                    existing.wait_id.clone(),
                                    ek,
                                    rk,
                                    chosen,
                                    cached_t.min_autonomy,
                                    refreshed_t.min_autonomy,
                                ));
                            }
                            _ => {}
                        }
                        if w.assumed {
                            existing.assumed = true;
                            r.assumed = true;
                            if let Some(reason) = w.assumption_reason.as_deref() {
                                if existing.assumption_reason.is_none() {
                                    existing.assumption_reason = Some(reason.to_owned());
                                }
                                if data.assumption_reason.is_none() {
                                    data.assumption_reason = Some(reason.to_owned());
                                    data_changed = true;
                                }
                            }
                        }
                    }
                    let mut reconcile_warned = false;
                    if let Some((wait_id, ek, rk, chosen, cached_min, refreshed_min)) = key_mismatch
                    {
                        if r.stage == APPROVE {
                            let expected_t =
                                crate::policy::decide(tx, policy::APPROVE_ACTION_KEY)?;
                            tracing::warn!(
                                run_id = %r.run_id,
                                wait_id = %wait_id,
                                cached_action_key = %ek,
                                refreshed_action_key = %rk,
                                chosen_action_key = %chosen,
                                expected = policy::APPROVE_ACTION_KEY,
                                cached_min_autonomy = cached_min,
                                refreshed_min_autonomy = refreshed_min,
                                expected_min_autonomy = expected_t.min_autonomy,
                                "requirements approval wait action key changed on recovery; keeping the stricter level"
                            );
                            event(
                                tx,
                                "REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH",
                                &r,
                                json!({
                                    "waitId": wait_id,
                                    "actionKey": rk,
                                    "cachedActionKey": ek,
                                    "chosenActionKey": chosen,
                                    "expectedActionKey": policy::APPROVE_ACTION_KEY,
                                    "actionMinAutonomy": refreshed_min,
                                    "cachedMinAutonomy": cached_min,
                                    "expectedMinAutonomy": expected_t.min_autonomy,
                                    "source": "reconcile",
                                }),
                            )?;
                            reconcile_warned = true;
                        }
                    }
                    if data_changed {
                        store::save_data(tx, &row.run_id, &data)?;
                    }
                    let should_approve = if r.stage == APPROVE {
                        match r.wait.as_ref() {
                            Some(wait)
                                if is_person_only_wait(tx, &r.run_id, &wait.wait_id)?
                                    || !super::auto_answer_allowed(
                                        wait,
                                        policy::CHOICE_APPROVE,
                                    ) =>
                            {
                                false
                            }
                            Some(wait) => matches!(
                                evaluate_approval_policy_with_warn(
                                    tx,
                                    &r,
                                    &data,
                                    wait,
                                    !reconcile_warned,
                                )?,
                                Ok(d) if is_automated_threshold(&d)
                            ),
                            None => false,
                        }
                    } else {
                        false
                    };
                    if should_approve {
                        let wait_id = w.wait_id.clone();
                        r.phase = phase::RESPOND.into();
                        r.pending_choice = Some(policy::CHOICE_APPROVE.into());
                        r.choice_at_ms = Some(now_ms);
                        r.answered_by = Some(crate::orc::asks::BY.into());
                        r.answered_on_device_id = None;
                        crate::orc::asks::settled(tx, crate::orc::asks::REQUIREMENTS, &r.run_id)?;
                        event(
                            tx,
                            "REQUIREMENTS.RUN.ANSWERED",
                            &r,
                            json!({
                                "waitId": wait_id,
                                "choice": policy::CHOICE_APPROVE,
                                "answeredBy": crate::orc::asks::BY,
                                "answers": 0
                            }),
                        )?;
                    }
                }
                ("step", _) if r.phase == phase::STEP && r.stage == a.stage_id => {
                    r.round = a.round;
                }
                _ => {
                    r.last_error = Some(
                        "This run is out of step with Tamma AI. It continues when Tamma AI answers."
                            .into(),
                    );
                }
            }
            r.updated_at_ms = now_ms;
            store::save(tx, &r)
        })
    }

    /// The server no longer has a run this computer waits on (e.g. pruned past cell retention).
    /// Instead of halting the requirements run and cancelling the parent workflow, transition it
    /// cleanly onto local recovery (preserving all local request/answer state) so work continues.
    fn requirements_end_missing(&self, run_id: &str, wait_id: Option<&str>) -> Result<bool> {
        let now_ms = self.now_ms();
        self.tx(|tx| {
            let mut row = store::load(tx, run_id)?;
            let same_wait = row.wait.as_ref().map(|w| w.wait_id.as_str()) == wait_id;
            if row.status != status::ACTIVE
                || row.phase != phase::HUMAN
                || !same_wait
                || row.pending_choice.is_some()
                || row.engine == "local"
            {
                return Ok(false);
            }
            row.engine = "local".into();
            row.remote_run_id = None;
            row.phase = phase::START.into();
            row.bookmark_token = None;
            row.waiting_for = "none".into();
            row.wait = None;
            row.pending_receipt = None;
            row.pending_choice = None;
            row.outcome_code = None;
            row.updated_at_ms = now_ms;
            store::save(tx, &row)?;
            Ok(false)
        })
    }

    /// Settles a requirements run and its work run that a crash left half-ended: a run that
    /// ended without its work being cancelled, or work that ended while its run is open.
    fn requirements_settle_pairs(&self, project: Option<&str>) {
        type PairRow = (String, String, String, Option<String>);
        let pairs: Result<Vec<PairRow>> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT r.run_id, r.status, w.workflow_id, r.outcome_code
                 FROM requirements_runs r JOIN workflows w ON w.workflow_id = r.work_workflow_id
                 WHERE (?1 IS NULL OR r.project_id = ?1)
                   AND ((r.status = 'active'
                         AND w.status IN ('cancelled', 'completed', 'dry_run_completed'))
                     OR (r.status = 'cancelled'
                         AND w.status IN ('waiting', 'running', 'escalated')
                         AND json_extract(w.params, '$.requirements.state') = 'gathering')
                     OR (r.status = 'halted'
                         AND r.outcome_code IN ('workflow_not_available', 'client_update_required')
                         AND w.status IN ('waiting', 'running', 'escalated')
                         AND json_extract(w.params, '$.requirements.state') = 'gathering'))",
            )?;
            let rows = stmt
                .query_map(params![project], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        });
        let pairs = match pairs {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "could not check requirements runs against their work");
                return;
            }
        };
        for (run_id, run_status, work, outcome_code) in pairs {
            if run_status == status::ACTIVE {
                if let Err(e) = self.requirements_cancel_run(&run_id, "work", false) {
                    tracing::warn!(run_id, error = %e, "requirements cancel failed");
                }
            } else if run_status == status::HALTED
                && matches!(
                    outcome_code.as_deref(),
                    Some("workflow_not_available" | "client_update_required")
                )
            {
                if let Ok(row) = self.read(|c| store::load(c, &run_id)) {
                    let (code, message) =
                        if outcome_code.as_deref() == Some("client_update_required") {
                            (
                                crate::inputs::CLIENT_UPDATE_REQUIRED,
                                crate::inputs::CLIENT_UPDATE_REQUIRED_MESSAGE,
                            )
                        } else {
                            (
                                crate::inputs::WORKFLOW_NOT_AVAILABLE,
                                crate::inputs::WORKFLOW_NOT_AVAILABLE_MESSAGE,
                            )
                        };
                    let err =
                        WorkflowError::coded(tamma_core::ErrorCode::InvalidRequest, code, message);
                    if let Err(e) = self.stop_work_run(&row, &err) {
                        tracing::warn!(run_id, work, error = %e, "failed to stop parent work for held requirements run");
                    }
                }
            } else {
                self.requirements_after(WorkAfter::Cancel(
                    work,
                    "The requirements run ended before the work was planned.",
                ));
            }
        }
    }

    /// A chat message to a thread with an open requirements run. `Ok(None)`: the message goes
    /// to Tamma as usual, because no run is open here or because the person replies to what Tamma
    /// asked in chat last (see [`route_chat`]). While the run waits on the person, a reply is
    /// the answer (or the approval or change); anything that reads as a new request, any
    /// message while the run is still working, a message that could answer both Tamma and the
    /// run, and any answer that can no longer be applied is held and the person is asked
    /// where it goes: never a second flow, never a dropped answer. A message that waited in the
    /// chat queue (`written`) answers only the wait that was open when it was written; at any
    /// other it is held like a message sent while the run worked.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn requirements_chat(
        &self,
        project: &str,
        thread: &str,
        orc_id: &str,
        message_id: &str,
        text: &str,
        author: ChatAuthor,
        written: Option<&Written>,
        command_id: Option<&str>,
        normalized: &Value,
    ) -> Result<Option<Value>> {
        // The run, Tamma's open question and the decision are read, and a held message is
        // written, in one transaction: a question Tamma posts meanwhile cannot fall between.
        let decided = self.tx(|tx| {
            let Some(row) = open_thread_run(tx, project, thread)? else {
                return Ok(None);
            };
            // A wait held for the Orchestrator is not the person's yet: their message goes to
            // the Orchestrator, which answers the run (`crate::orc::asks`).
            if held_wait(tx, &row)? {
                return Ok(None);
            }
            let waiting = row.phase == phase::HUMAN && written.is_none_or(|w| saw_wait(w, &row));
            // Only the person replies to Tamma's question: anyone else's message is routed as
            // if Tamma asked nothing, and so held and refused below.
            let asked = author.person && tamma_question_open(tx, project, message_id, written)?;
            let plan = match route_chat(text, waiting.then_some(row.stage.as_str()), asked) {
                // A reply to Tamma's open question is a chat turn like any other, as with no run.
                ChatTarget::Tamma => return Ok(None),
                ChatTarget::Run(route) => Plan::Run(route),
                ChatTarget::AskWhich => Plan::Which,
            };
            // An approval word is taken only as the person's first reply to the document, as a
            // reply the Orchestrator passes on (`crate::orc::asks::not_first_reply`).
            let plan = match plan {
                Plan::Run(ChatRoute::Approve) => match not_first(tx, &row, message_id)? {
                    Some(why) => Plan::NotTaken(why),
                    None => plan,
                },
                _ => plan,
            };
            let held = !author.person || matches!(plan, Plan::Run(ChatRoute::Ask) | Plan::Which);
            if held {
                // Only an asked question can be ambiguous, and only the person's message is asked about.
                let for_tamma = plan == Plan::Which;
                hold_message(tx, &row.run_id, message_id, text, author.person, for_tamma)?;
            }
            Ok(Some((row, plan, held)))
        })?;
        let Some((row, plan, held)) = decided else {
            return Ok(None);
        };
        let waiting = row.phase == phase::HUMAN;
        let wait_id = row
            .wait
            .as_ref()
            .filter(|_| waiting)
            .map(|w| w.wait_id.clone())
            .unwrap_or_default();
        let mut answered = false;
        let (reply, route_name, reply_kind) = if !author.person {
            (
                "Tamma is waiting for the person's answers in this thread, so this message was not taken as an answer.".to_owned(),
                "refused",
                "refused",
            )
        } else {
            let clipped = Some(clip(text, MAX_ANSWER_CHARS));
            let input = |choice| AnswerInput {
                choice,
                answers: Vec::new(),
                note: None,
                change: None,
                by: "person",
                on_device: author.device.clone(),
                command_id: Some(message_id),
                person_message_id: None,
                held: None,
                receipt: None,
                automated_only: false,
                assumptions: Vec::new(),
            };
            let outcome = match plan {
                Plan::Run(ChatRoute::Answer) => self
                    .requirements_answer(
                        &row.run_id,
                        &wait_id,
                        AnswerInput {
                            note: clipped,
                            ..input(policy::CHOICE_ANSWER)
                        },
                    )
                    .map(|_| {
                        (
                            "Thanks. Tamma is adding your answer to the request.",
                            "answer",
                        )
                    }),
                Plan::Run(ChatRoute::Approve) => self
                    .requirements_answer(&row.run_id, &wait_id, input(policy::CHOICE_APPROVE))
                    .map(|_| {
                        (
                            "Approved. The work goes ahead with these requirements.",
                            "approve",
                        )
                    }),
                Plan::Run(ChatRoute::Change) => self
                    .requirements_answer(
                        &row.run_id,
                        &wait_id,
                        AnswerInput {
                            change: clipped,
                            ..input(policy::CHOICE_CHANGE)
                        },
                    )
                    .map(|_| ("Tamma is changing the requirements as you asked.", "change")),
                // A generic yes approves nothing: the person is told how to approve, and the
                // card stays.
                Plan::Run(ChatRoute::NotExact) => Ok((
                    if crate::orc::asks::reads_arabic(text) {
                        NOT_EXACT_IN_THREAD_AR
                    } else {
                        NOT_EXACT_IN_THREAD
                    },
                    "not_exact",
                )),
                Plan::NotTaken(why) => Ok((why.reply(text), why.code())),
                Plan::Which => Ok((ROUTE_QUESTION_TAMMA, "ask")),
                Plan::Run(ChatRoute::Ask) => Ok((ROUTE_QUESTION, "ask")),
            };
            // An answer that can no longer be applied (the run moved meanwhile) is held too.
            // Its card is no "how to answer" reply: the person's words were a real answer.
            let (reply, name, kind) = match outcome {
                Ok((reply, name)) => (reply, name, name),
                Err(_) => (ROUTE_QUESTION, "ask", "ask_after_failed_answer"),
            };
            answered = !matches!(
                name,
                "ask" | "not_exact" | "not_first" | "not_shown" | "not_taken"
            );
            (reply.to_owned(), name, kind)
        };
        let now = self.now();
        let response = self.tx(|tx| {
            tx.execute(
                "UPDATE orc_messages SET state = 'handled' WHERE message_id = ?1",
                [message_id],
            )?;
            // An answer the run could no longer take is held now (as a plain message).
            if !held && route_name == "ask" {
                hold_message(tx, &row.run_id, message_id, text, true, false)?;
            }
            if route_name == "ask" {
                event(
                    tx,
                    "REQUIREMENTS.ROUTE.ASKED",
                    &row,
                    json!({"messageId": message_id, "waitId": wait_id}),
                )?;
            }
            let kind = if route_name == "ask" {
                "requirements.route"
            } else {
                "reply"
            };
            let reply_id = crate::orc::record_message(
                tx,
                &crate::orc::OrcMessage {
                    channel: "chat",
                    direction: "outbound",
                    project_id: project,
                    kind,
                    // `reply_kind` names the reply: only how to answer the approval
                    // (`not_exact`) and the card asking where a held message goes (`ask`) leave
                    // the person's next message their first reply (`asks::not_first_reply`).
                    body: json!({"text": reply, "run_id": row.run_id, "message_id": message_id,
                        "reply_kind": reply_kind}),
                    correlation_id: command_id,
                    causation_id: Some(message_id),
                },
                &now,
            )?;
            ev(
                "ORC.MESSAGE.APPENDED",
                json!({"projectId": project, "text": reply, "author": "orc", "messageId": reply_id,
                    "inReplyTo": message_id, "kind": kind, "runId": row.run_id}),
            )
            .tag("projectId", project)
            .tag("orcId", orc_id)
            .emit(tx)?;
            let response = json!({
                "message_id": message_id,
                "reply_id": reply_id,
                "reply": reply,
                "tool_results": [],
                "requirements": {"run_id": row.run_id, "route": route_name},
                "orc": crate::orc::orc_row(tx, project)?,
                "replayed": false,
            });
            if let Some(cid) = command_id {
                let (digest, _) = receipt_lookup(tx, "orc.chat", cid, normalized)?;
                receipt_store(tx, "orc.chat", cid, &digest, &response)?;
            }
            Ok(response)
        })?;
        if answered {
            self.kick_requirements(&row.run_id);
        }
        Ok(Some(response))
    }

    /// `requirements.route`: the person's answer to "Answer to the open questions, or a new
    /// request?" for a held chat message. `answer` gives it to the run (to the open wait, or,
    /// while the run works, to its answers for the next steps to read); `new_request` returns
    /// it for a normal Tamma turn (the caller runs it); `dismiss` drops it. Each resolves the
    /// held message, so no card is left for a choice the person already made.
    pub(crate) fn requirements_route_held(
        &self,
        raw: Value,
        principal: &str,
    ) -> Result<(RequirementsRunRow, String, String)> {
        let p: RouteParams = parse(raw)?;
        if is_agent_principal(principal) {
            return Err(WorkflowError::invalid(
                "Only the person can say where their message goes.",
            ));
        }
        if !ROUTES.contains(&p.route.as_str()) {
            return Err(WorkflowError::invalid(
                "`route` must be answer, new_request or dismiss",
            ));
        }
        // The held message stays held until it is applied (an answer consumes it in the same
        // transaction; a new request is dropped once its Tamma turn ran).
        let (row, text, person) = self.read(|c| {
            let row = store::load(c, &p.run_id)?;
            let data = store::data(c, &p.run_id)?;
            let message = match &data.held_message {
                Some(Value::Array(a)) => {
                    a.iter().find(|m| m["message_id"] == p.message_id.as_str())
                }
                _ => None,
            }
            .ok_or_else(held_gone)?;
            Ok((
                row,
                message["text"].as_str().unwrap_or_default().to_owned(),
                message["person"] == true,
            ))
        })?;
        match p.route.as_str() {
            // Only the person's own message answers their questions or changes their
            // requirements, at a wait or while the run works.
            "answer" if !person => {
                return Err(WorkflowError::invalid(HELD_NOT_THE_PERSONS));
            }
            "answer" => self.route_held_answer(&row, &p.message_id, &text, principal)?,
            "dismiss" => self.requirements_drop_held(&row.run_id, &p.message_id, "dismiss")?,
            _ => {}
        }
        Ok((row, p.message_id, text))
    }

    /// A held message the person says is an answer. While the run waits for the person it
    /// answers that wait (a change, at the document); while the run works on its own it joins
    /// the answers its next steps read. Either way it stops being held. An ended run takes
    /// no answer.
    fn route_held_answer(
        &self,
        row: &RequirementsRunRow,
        message_id: &str,
        text: &str,
        principal: &str,
    ) -> Result<()> {
        let clipped = clip(text, MAX_ANSWER_CHARS);
        let mut row = row.clone();
        // The run can reach a wait between a look and the transaction: the message then
        // answers that wait (looked at again), never joins answers the waiting document lacks.
        for _ in 0..MAX_ROUTE_ATTEMPTS {
            let at_wait = row.status == status::ACTIVE
                && row.phase == phase::HUMAN
                && !self.read(|c| held_wait(c, &row))?;
            if let (true, Some(wait)) = (at_wait, row.wait.as_ref()) {
                let approve = row.stage == APPROVE;
                let answered = self.requirements_answer(
                    &row.run_id,
                    &wait.wait_id,
                    AnswerInput {
                        choice: if approve {
                            policy::CHOICE_CHANGE
                        } else {
                            policy::CHOICE_ANSWER
                        },
                        answers: Vec::new(),
                        note: (!approve).then(|| clipped.clone()),
                        change: approve.then(|| clipped.clone()),
                        by: "person",
                        on_device: self.device_of(principal),
                        command_id: Some(message_id),
                        person_message_id: None,
                        held: Some(message_id),
                        receipt: None,
                        automated_only: false,
                        assumptions: Vec::new(),
                    },
                );
                match answered {
                    Ok(_) => {
                        self.kick_requirements(&row.run_id);
                        return Ok(());
                    }
                    // The run moved on meanwhile: it is no longer waiting, record it below.
                    Err(e) if e.code == tamma_core::ErrorCode::Conflict => {}
                    Err(e) => return Err(e),
                }
            }
            #[cfg(feature = "test-fixtures")]
            test_hooks::before_busy_route(&row.run_id);
            let now_ms = self.now_ms();
            let routed = self.tx(|tx| {
                let mut row = store::load(tx, &row.run_id)?;
                if row.status != status::ACTIVE {
                    return Err(WorkflowError::conflict(
                        "Tamma is no longer waiting for this answer.",
                    ));
                }
                if row.phase == phase::HUMAN && row.wait.is_some() && !held_wait(tx, &row)? {
                    return Ok(Some(row));
                }
                // The approval is on its way: the run ends with the approved document, so the
                // message stays held for the person to send again.
                if row.phase == phase::RESPOND
                    && row.stage == APPROVE
                    && row.pending_choice.as_deref() == Some(policy::CHOICE_APPROVE)
                {
                    return Err(WorkflowError::conflict(
                        "The requirements are being approved. Your message is kept; send it as a change once they are.",
                    ));
                }
                let mut data = store::data(tx, &row.run_id)?;
                if !take_held(&mut data, message_id) {
                    return Err(held_gone());
                }
                crate::orc::asks::consume_person_message_if_chat(
                    tx,
                    crate::orc::asks::REQUIREMENTS,
                    &row.run_id,
                    "busy",
                    "answer",
                    &row.project_id,
                    message_id,
                )?;
                // The document is written (on its way to approval, or waiting at approval while
                // held for the orchestrator): mark it unwritten so the document is rewritten or
                // goes to the person rather than being approved without this message.
                let unwritten = (row.phase == phase::STEP
                    && row.stage == WRITE
                    && row.pending_receipt.is_some())
                    || (row.phase == phase::HUMAN && row.stage == APPROVE);
                data.answers.push(AnswerRound {
                    round: row.round,
                    answers: Vec::new(),
                    note: Some(clipped.clone()),
                    busy: true,
                    informs_only: false,
                    unwritten,
                    // The person's own held message: `requirements_route` refuses an agent.
                    by: Some(crate::orc::asks::PERSON.to_owned()),
                    ..AnswerRound::default()
                });
                row.updated_at_ms = now_ms;
                store::save(tx, &row)?;
                store::save_data(tx, &row.run_id, &data)?;
                event(
                    tx,
                    "REQUIREMENTS.ROUTE.RESOLVED",
                    &row,
                    json!({"messageId": message_id, "route": "answer"}),
                )?;
                Ok(None)
            })?;
            match routed {
                None => return Ok(()),
                Some(fresh) => row = fresh,
            }
        }
        Err(WorkflowError::conflict(
            "Tamma's requirements run keeps moving. Send the answer again.",
        ))
    }

    /// Drops a held chat message once it was handled as a new request, or dismissed, and says
    /// so (ids only: the message's text stays in the store).
    pub(crate) fn requirements_drop_held(
        &self,
        run_id: &str,
        message_id: &str,
        route: &str,
    ) -> Result<()> {
        self.tx(|tx| {
            let row = store::load(tx, run_id)?;
            let mut data = store::data(tx, run_id)?;
            if !take_held(&mut data, message_id) {
                return Err(held_gone());
            }
            store::save_data(tx, run_id, &data)?;
            event(
                tx,
                "REQUIREMENTS.ROUTE.RESOLVED",
                &row,
                json!({"messageId": message_id, "route": route}),
            )
        })
    }
}

/// What running the current stage here gave.
enum StageRun {
    /// The receipt to send.
    Receipt(ReqReceipt),
    /// The run moved meanwhile: look at it again.
    Moved,
    /// The answers grew while the document was written: write it again.
    Again,
}

/// How often a run's approval is answered on its own with messages that arrived after the
/// document was written, so the document is written again with them.
const MAX_LATE_CHANGES: u32 = 1;

/// How often a held answer looks at the run again when it reached a wait meanwhile.
const MAX_ROUTE_ATTEMPTS: u32 = 3;

/// How often one drive writes the document again because the person's answers grew while it
/// was being written (a flood of late messages cannot keep the writer busy forever; what is
/// still unwritten after that is written again before approval).
const MAX_WRITE_RERUNS: u32 = 2;

/// Hooks the tests use to reproduce races (never built into the daemon or Desktop).
#[cfg(feature = "test-fixtures")]
pub mod test_hooks {
    use std::collections::HashMap;
    use std::sync::Mutex;

    type Hook = Box<dyn FnOnce() + Send>;

    static BEFORE_BUSY_ROUTE: Mutex<Option<HashMap<String, Hook>>> = Mutex::new(None);

    /// Runs `hook` once, for run `run_id`, between a held answer's look at the run and the
    /// transaction that records it while the run works.
    pub fn set_before_busy_route(run_id: &str, hook: impl FnOnce() + Send + 'static) {
        let mut hooks = BEFORE_BUSY_ROUTE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        hooks
            .get_or_insert_with(HashMap::new)
            .insert(run_id.to_owned(), Box::new(hook));
    }

    pub(crate) fn before_busy_route(run_id: &str) {
        let hook = BEFORE_BUSY_ROUTE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .and_then(|h| h.remove(run_id));
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// Removes held message `message_id` from the run's data; false when it is not held.
fn take_held(data: &mut store::LocalData, message_id: &str) -> bool {
    let mut list = match data.held_message.take() {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    let before = list.len();
    list.retain(|m| m["message_id"] != message_id);
    let taken = list.len() != before;
    data.held_message = (!list.is_empty()).then_some(Value::Array(list));
    taken
}

/// The open requirements run of a project's thread, if any.
pub(crate) fn open_thread_run(
    conn: &Connection,
    project: &str,
    thread: &str,
) -> Result<Option<RequirementsRunRow>> {
    Ok(store::list(conn, Some(project), Some(thread), true, 1)?
        .into_iter()
        .next())
}

/// Shows the questions in this computer's wording (the server holds a scrubbed copy).
fn overlay_local_wording(questions: &mut [ReqQuestion], local: &[ReqQuestion]) {
    for q in questions {
        if let Some(l) = local.iter().find(|l| l.id == q.id) {
            q.text.clone_from(&l.text);
            q.options.clone_from(&l.options);
        }
    }
}

fn wire_context(conn: &Connection, row: &RequirementsRunRow) -> Result<RunContext> {
    let salt = salt(conn)?;
    Ok(RunContext {
        device_id: "local".into(),
        thread_id: row.wire_thread_id.clone(),
        project_id: row.wire_project_id.clone(),
        request_id: Some(wire_id(
            &salt,
            "r",
            row.request_id.as_deref().unwrap_or(&row.run_id),
        )),
        origin: row.origin.clone(),
    })
}

/// Opens the work run's gate: it plans from the approved document now.
fn release_work(tx: &Connection, row: &RequirementsRunRow, work: &str, now: &str) -> Result<()> {
    let Some(wf) = load_workflow(tx, work).ok() else {
        return Ok(());
    };
    let mut params = wf.params.clone();
    params["requirements"] = json!({
        "state": "accepted",
        "run_id": row.run_id,
        "engine": row.engine,
        "workflow_id": row.workflow_id,
        "document_sha256": row.document_sha256,
        "assumed": row.assumed,
        "cause_unknown": row.cause_unknown,
        "next_workflow_id": row.next_workflow_id,
    });
    tx.execute(
        "UPDATE workflows SET params = ?2,
            status = CASE WHEN status = 'waiting' THEN 'running' ELSE status END,
            updated_at = ?3
         WHERE workflow_id = ?1",
        params![work, serde_json::to_string(&params)?, now],
    )?;
    Ok(())
}

/// Returns true when a person's approval text contains substantive answer wording beyond bare
/// approval phrasing (e.g. `"Approve with both choices"` or `"Approve: use original series
/// order"`), so generic `"Yes, approve these requirements"`, `"Agreed"`, `"Looks good to me"`,
/// or bare Arabic `"موافق"` never falsely marks unanswered `## Open points` as settled.
fn is_substantive_open_point_answer(text: &str) -> bool {
    const FILLER: &[&str] = &[
        "yes",
        "yeah",
        "yep",
        "sure",
        "ok",
        "okay",
        "please",
        "go",
        "ahead",
        "and",
        "do",
        "it",
        "now",
        "i",
        "we",
        "to",
        "me",
        "approve",
        "approved",
        "accept",
        "accepted",
        "confirm",
        "confirmed",
        "agreed",
        "agree",
        "looks",
        "good",
        "fine",
        "great",
        "lgtm",
        "ship",
        "proceed",
        "this",
        "that",
        "these",
        "those",
        "the",
        "them",
        "requirements",
        "requirement",
        "plan",
        "spec",
        "document",
        "doc",
        "thanks",
        "thank",
        "you",
        "موافق",
        "أوافق",
        "اعتمد",
        "نعم",
    ];
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .map(|w| w.trim_matches('\'').to_lowercase())
        .filter(|w| !w.is_empty())
        .any(|w| !FILLER.contains(&w.as_str()))
}

/// Maps a substantive approval reply onto ONLY the open points it actually settles:
/// Returns true when a clause expresses deferral or indecision rather than an affirmative
/// resolution of an open point (e.g. `"Leave the calendar client undecided."`, `"Keep the export
/// format open."`, `"TBD"`, `"decide later"`, `"not sure yet"`).
fn is_deferred_clause(clause_lower: &str) -> bool {
    const DEFERRAL_PHRASES: &[&str] = &[
        "undecided",
        "unsettled",
        "unresolved",
        "not decided",
        "haven't decided",
        "havent decided",
        "still open",
        "keep open",
        "leave open",
        "left open",
        "open for now",
        "decide later",
        "for later",
        "deferred",
        "postponed",
        "not sure",
        "unsure",
        "don't know",
        "dont know",
        "do not know",
        "unanswered",
        "need to think",
        "no answer",
        "skip this",
        "skip that",
    ];
    if DEFERRAL_PHRASES.iter().any(|p| clause_lower.contains(p)) {
        return true;
    }
    let words: std::collections::BTreeSet<&str> = clause_lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words
        .iter()
        .any(|w| matches!(*w, "tbd" | "tbc" | "defer" | "postpone"))
    {
        return true;
    }
    let has_defer_verb = words
        .iter()
        .any(|w| matches!(*w, "leave" | "keep" | "hold" | "revisit"));
    let has_open_state = words.iter().any(|w| {
        matches!(
            *w,
            "open" | "undecided" | "unsettled" | "unresolved" | "later" | "pending"
        )
    });
    has_defer_verb && has_open_state
}

/// Splits an approval reply into clause segments so an explicit deferral on one point
/// (`"Leave the calendar client undecided."`) never rides on an affirmative answer to another.
fn split_reply_clauses(text: &str) -> Vec<&str> {
    let mut clauses = Vec::new();
    for part in text.split(['.', ';', '\n']) {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            clauses.push(trimmed);
        }
    }
    if clauses.is_empty() && !text.trim().is_empty() {
        clauses.push(text.trim());
    }
    clauses
}

/// Maps a substantive approval reply onto ONLY the open points it affirmatively resolves:
/// - Any explicit deferral/indecision clause (`"undecided"`, `"leave … open"`, `"TBD"`, etc.)
///   never settles a point (and vetoes settlement of any point it names).
/// - Single open point: settled by a substantive reply with no deferral wording.
/// - Multiple open points:
///   1. Explicit all-points settlement (`"both choices"` / `"both options"` / `"both points"`
///      when there are 2 points, or `"all choices"` / `"all options"` / `"all open points"` /
///      `"all defaults"` for any count) when no clause defers a point.
///   2. Otherwise, settle ONLY the specific open points that match a non-deferral clause by
///      distinctive topic keywords AND are not matched by any deferral clause.
fn settled_open_points_from_reply(open: &[String], text: &str) -> Vec<(String, String)> {
    if open.is_empty() || !is_substantive_open_point_answer(text) {
        return Vec::new();
    }
    let clauses = split_reply_clauses(text);
    let has_any_deferral = clauses
        .iter()
        .any(|c| is_deferred_clause(&c.to_lowercase()));

    if open.len() == 1 {
        if has_any_deferral {
            return Vec::new();
        }
        return vec![(open[0].clone(), text.to_owned())];
    }
    let lower = text.to_lowercase();
    let settles_all = !has_any_deferral
        && ([
            "all choices",
            "all options",
            "all open points",
            "all points",
            "all defaults",
        ]
        .iter()
        .any(|p| lower.contains(p))
            || (open.len() == 2
                && [
                    "both choices",
                    "both options",
                    "both points",
                    "both defaults",
                ]
                .iter()
                .any(|p| lower.contains(p))));
    if settles_all {
        return open.iter().map(|p| (p.clone(), text.to_owned())).collect();
    }
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "should", "must", "would",
        "could", "which", "what", "when", "where", "after", "before", "have", "been", "already",
        "does", "will", "only", "also", "other", "their", "there", "these", "those", "such", "use",
        "using", "approve", "approved", "yes", "please",
    ];
    let tokens = |s: &str| -> std::collections::BTreeSet<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .map(str::to_lowercase)
            .filter(|w| w.len() >= 4 && !STOP.contains(&w.as_str()))
            .collect()
    };
    let mut affirmative_clauses: Vec<(&str, std::collections::BTreeSet<String>)> = Vec::new();
    let mut deferred_tokens: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for clause in &clauses {
        let clause_lower = clause.to_lowercase();
        let toks = tokens(clause);
        if is_deferred_clause(&clause_lower) {
            deferred_tokens.extend(toks);
        } else if is_substantive_open_point_answer(clause) {
            affirmative_clauses.push((clause, toks));
        }
    }
    open.iter()
        .filter_map(|point| {
            let pt = tokens(point);
            if pt.iter().any(|tok| deferred_tokens.contains(tok)) {
                return None;
            }
            let matched = affirmative_clauses
                .iter()
                .find(|(_, toks)| pt.iter().any(|tok| toks.contains(tok)))?;
            Some((point.clone(), matched.0.to_owned()))
        })
        .collect()
}

/// A new requirements run id.
pub(crate) fn new_run_id() -> String {
    format!("{RUN_PREFIX}{}", new_id())
}

/// A requirements turn's own private temp folder, removed when the turn ends.
struct TurnTemp {
    dir: std::path::PathBuf,
    id: String,
}

impl Drop for TurnTemp {
    fn drop(&mut self) {
        crate::evidence::remove_run_temp_dir(&self.dir, &self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1109 re-review, blocker 2: the codes a write was sent back for since its last document.
    /// A retry record saved before `codes` was kept still names its one code.
    #[test]
    fn a_retry_record_names_every_code_and_an_older_one_its_last() {
        assert_eq!(
            sent_back_codes(&json!({"note": "n", "code": "linked_open_points"})),
            ["linked_open_points"]
        );
        assert!(sent_back_codes(&json!({"note": "n", "code": null})).is_empty());
        assert_eq!(
            sent_back_codes(&json!({"note": "n", "code": "asked_items",
                "codes": ["deferred_assumptions", "asked_items"]})),
            ["deferred_assumptions", "asked_items"]
        );
    }

    #[test]
    fn the_persons_note_and_tammas_in_one_round_have_their_own_ids() {
        let note = |by: Option<&str>, busy: bool| AnswerRound {
            round: 1,
            note: Some("A note.".into()),
            busy,
            by: by.map(str::to_owned),
            ..AnswerRound::default()
        };
        let theirs = note_id("run-1", &note(Some("person"), false), 0);
        let tammas = note_id("run-1", &note(Some("orchestrator"), false), 1);
        assert_eq!(theirs, "run-1:r1:note");
        assert_eq!(tammas, "run-1:r1:tamma-note");
        assert_ne!(theirs, tammas);
        assert_eq!(
            note_id("run-1", &note(Some("person"), true), 2),
            "run-1:r1:note2"
        );
        // A round kept before rounds named their author is not taken as the person's.
        assert_eq!(
            note_id("run-1", &note(None, false), 3),
            "run-1:r1:tamma-note"
        );
    }
}
