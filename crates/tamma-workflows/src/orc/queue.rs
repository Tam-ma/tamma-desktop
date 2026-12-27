//! The project chat's message queue (#976 A): what the person sends is stored at once, in
//! order, and read by the Orchestrator one message and one turn at a time per project, so Send
//! never waits on a reply and never on another project.
//!
//! Code here holds only the primitives (enqueue, edit, remove, send again, list, and the
//! per-project drain) and fail-closed floors: at most [`MAX_WAITING`] waiting messages per
//! project, the chat's own size limits per message, and durability. Messages are never joined:
//! "approve" and "thanks" together say neither. Any grouping or routing rule belongs to the
//! `chat.message.route` flow, never to code here.
//!
//! A message moves `waiting → picked → done | failed | interrupted`, or `waiting → removed`.
//! Edit, remove and the claim that picks a message up are each one conditional update in one
//! transaction, so exactly one of them wins. A turn that was cut off is never run again on its
//! own: it shows as `interrupted` until the person sends it again or removes it. A run or start
//! card a turn makes carries the message's id (`input.queued_message`), so a turn for the same
//! message never starts or proposes that work a second time while it is open. A turn's other
//! effects (an answer, a thread launched, a schedule run, a project made) are not keyed to the
//! message, and Send again can repeat them. A message Tamma answered (`done`) or the person
//! removed keeps its id and state but not its text or files; one whose turn failed or was
//! refused keeps both. Once the daemon is stopping nothing more is picked up: what waits is read
//! after the restart.
//!
//! A message answers only what was posted before it was written ([`Written`]), however long it
//! waited and however often it is sent again. An edit is written when its box opened.
//!
//! An outage of the accounts belongs to no message ([`outage`]): the one being read fails with
//! it and the project's queue pauses, so the rest wait instead of failing one by one. It goes
//! on when an account can answer again, or when the person says so.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::{ErrorCode, RequestDigest};

use super::{bounded_chat_input, chat_text, ChatAttachmentInput, DEFAULT_PROJECT};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{lock, new_id, receipt_lookup, stable_id, Workflows};

/// Waiting messages one project may hold. More are refused: the person sees why, nothing is
/// dropped.
pub const MAX_WAITING: usize = 50;

/// How often the write that settles a read message is tried before its reader gives up.
pub const SETTLE_TRIES: u32 = 4;

/// The wait before the first retry of that write; each later one waits twice as long.
const SETTLE_PAUSE: Duration = Duration::from_millis(50);

/// The failure code of a message whose cause has none of its own.
const OTHER: &str = "other";

/// Whether a turn that failed with `code` says nothing about its message: no account can
/// answer, or the disk is full, and the next message would fail the same way.
///
/// A safety floor, not policy: it only keeps the queue from failing every waiting message in
/// turn. A code missing here fails one message more before the person sees why; a flow may
/// pause sooner, never later.
fn outage(code: &str) -> bool {
    use crate::ports::{NO_ACCOUNT, PROVIDERS_UNAVAILABLE, QUOTA_EXHAUSTED, WAITING_FOR_LIMITS};
    matches!(
        code,
        QUOTA_EXHAUSTED
            | PROVIDERS_UNAVAILABLE
            | NO_ACCOUNT
            | WAITING_FOR_LIMITS
            | crate::ports::DISK_FULL
    )
}

/// Runs a project's queue off the request path (installed by the host). Without one, the
/// queue is drained inside the call that filled it.
pub type ChatQueueRunner = Arc<dyn Fn(String) + Send + Sync>;

/// Whether the host is stopping: then nothing more is picked up.
pub type ChatQueueStopping = Arc<dyn Fn() -> bool + Send + Sync>;

/// What the person could have seen when they wrote a message: it answers, approves and confirms
/// nothing posted later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Written {
    /// The newest chat message then (`orc_messages.seq`).
    #[serde(rename = "seq")]
    pub seen_seq: i64,
    /// The questions that were the person's to answer then ([`super::asks::with_person`]).
    pub waits: Vec<String>,
    /// True when more than one wait was visible when the person began writing/editing, even if
    /// intersecting with currently-open waits later reduces `waits` to one entry.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ambiguous_when_written: bool,
}

impl Written {
    fn now(conn: &Connection, project: &str) -> Result<Self> {
        let waits = super::asks::with_person(conn, project)?;
        let ambiguous_when_written = waits.len() > 1;
        Ok(Self {
            seen_seq: conn.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM orc_messages WHERE project_id = ?1",
                [project],
                |r| r.get(0),
            )?,
            waits,
            ambiguous_when_written,
        })
    }

    /// What the caller says was on screen (`seen`, as [`Workflows::orc_queue_list`] gave it),
    /// never more than there is now. `None` when it says nothing that can be read.
    fn then(conn: &Connection, project: &str, seen: Option<&str>) -> Result<Option<Self>> {
        let Some(then) = seen.and_then(|s| serde_json::from_str::<Self>(s).ok()) else {
            return Ok(None);
        };
        let mut now = Self::now(conn, project)?;
        let ambiguous = then.ambiguous_when_written || then.waits.len() > 1 || now.waits.len() > 1;
        now.seen_seq = now.seen_seq.min(then.seen_seq);
        now.waits.retain(|w| then.waits.contains(w));
        now.ambiguous_when_written = ambiguous;
        Ok(Some(now))
    }

    fn encode_waits(&self) -> Result<String> {
        if self.ambiguous_when_written {
            Ok(serde_json::to_string(&json!({
                "waits": self.waits,
                "ambiguous": true,
            }))?)
        } else {
            Ok(serde_json::to_string(&self.waits)?)
        }
    }

    fn decode_waits(raw: &str) -> (Vec<String>, bool) {
        if let Ok(waits) = serde_json::from_str::<Vec<String>>(raw) {
            let ambiguous = waits.len() > 1;
            return (waits, ambiguous);
        }
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            let waits: Vec<String> = serde_json::from_value(v["waits"].clone()).unwrap_or_default();
            let ambiguous = v["ambiguous"] == true || waits.len() > 1;
            return (waits, ambiguous);
        }
        (Vec::new(), false)
    }
}

/// Schema 22 ([`crate::db`]).
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chat_queue (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    queue_id TEXT NOT NULL UNIQUE,
    project_id TEXT NOT NULL,
    command_id TEXT,
    digest TEXT NOT NULL,
    text TEXT NOT NULL,
    attachments TEXT,
    model TEXT,
    options TEXT,
    author TEXT NOT NULL,
    person INTEGER NOT NULL,
    root_path TEXT,
    state TEXT NOT NULL,
    turn_id TEXT,
    failure TEXT,
    seen_seq INTEGER NOT NULL,
    seen_waits TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS chat_queue_by_project ON chat_queue(project_id, state, seq);
CREATE UNIQUE INDEX IF NOT EXISTS chat_queue_by_command
    ON chat_queue(project_id, command_id) WHERE command_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS chat_queue_paused (
    project_id TEXT PRIMARY KEY,
    failure TEXT NOT NULL,
    resumes_itself INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS workflows_by_queued_message
    ON workflows(json_extract(params, '$.input.queued_message'))
    WHERE json_extract(params, '$.input.queued_message') IS NOT NULL;
CREATE INDEX IF NOT EXISTS start_proposals_by_queued_message
    ON orc_messages(json_extract(body, '$.input.queued_message'))
    WHERE kind = 'start.proposal';
";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnqueueParams {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    attachments: Vec<ChatAttachmentInput>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    model: Option<tamma_providers::hub::ModelPin>,
    #[serde(default)]
    options: Option<tamma_providers::driver::TurnOptions>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemParams {
    project_id: String,
    queue_id: String,
    #[serde(default)]
    text: Option<String>,
    /// What the person could see when they opened the message to change it.
    #[serde(default)]
    seen: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectParams {
    project_id: String,
}

/// The message one turn reads.
struct Picked {
    queue_id: String,
    /// The turn's `orc.chat` command id.
    turn_id: String,
    project: String,
    raw: Value,
    author: String,
    person: bool,
    root_path: Option<String>,
    written: Written,
    /// The run an earlier reply to this message started, though it failed to finish.
    started_run: Option<String>,
    /// An earlier reply to this message proposed work on a card that still waits.
    proposed: bool,
}

/// The run a reply to the message of this `chat_queue` row started, while it is not over. The
/// run itself carries the message's id (`input.queued_message`, written with the run), so a
/// daemon that died between the start and the turn's record of it still finds it.
///
/// Found by its partial index: the `IS NOT NULL` term lets SQLite use it, and the unary `+`
/// keeps the column's TEXT affinity off the comparison, without which SQLite reads the whole
/// index instead of seeking into it.
///
/// `INDEXED BY` (here and in [`OPEN_CARD`]) is a pin, not what makes SQLite seek: with the `+`,
/// it picks the index by itself. If a later SQLite or schema change stops it from using the
/// index, the query fails instead of quietly reading every row. The plan test
/// (`the_work_an_earlier_reply_made_is_found_by_index`) checks the seek itself.
const OPEN_RUN: &str = "(SELECT w.workflow_id FROM workflows w
    INDEXED BY workflows_by_queued_message
    WHERE json_extract(w.params, '$.input.queued_message') = +chat_queue.queue_id
      AND json_extract(w.params, '$.input.queued_message') IS NOT NULL
      AND w.status IN ('running', 'waiting', 'escalated')
    ORDER BY w.created_at DESC LIMIT 1)";

/// Whether a reply to the message of this `chat_queue` row proposed work on a start card that
/// still waits for the person (or is being approved): the card carries the message's id too.
const OPEN_CARD: &str = "EXISTS(SELECT 1 FROM orc_messages m
    INDEXED BY start_proposals_by_queued_message
    WHERE m.project_id = chat_queue.project_id AND m.kind = 'start.proposal'
      AND m.state IN ('recorded', 'approving')
      AND json_extract(m.body, '$.input.queued_message') = +chat_queue.queue_id)";

/// The messages the person sees in a project's queue (`?1`). Only one Tamma did not finish
/// reading can have started work: the others are never looked up.
fn list_sql() -> String {
    format!(
        "SELECT queue_id, command_id, text, attachments, state, failure, created_at,
            CASE WHEN state IN ('picked', 'failed', 'interrupted') THEN {OPEN_RUN} IS NOT NULL
                ELSE 0 END
         FROM chat_queue
         WHERE project_id = ?1 AND state IN ('waiting', 'picked', 'failed', 'interrupted')
         ORDER BY seq"
    )
}

/// The next message of a project's queue (`?1`): one left picked, else the oldest waiting
/// one unless the queue is paused (`?2`). The work an earlier reply made is looked up by index,
/// for each message SQLite considers before its `LIMIT`.
fn next_sql() -> String {
    format!(
        "SELECT queue_id, turn_id, command_id, text, attachments, model, options,
            author, person, root_path, seen_seq, seen_waits, {OPEN_RUN}, {OPEN_CARD}
         FROM chat_queue WHERE project_id = ?1
           AND (state = 'picked' OR (state = 'waiting' AND NOT ?2))
         ORDER BY state = 'waiting', seq LIMIT 1"
    )
}

/// What a turn knows about the queued message it reads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Queued<'a> {
    /// The message's id: a run or card this turn makes carries it.
    pub queue_id: &'a str,
    pub written: &'a Written,
    /// The run an earlier reply to it started, while that run is not over: the same work never
    /// starts beside it.
    pub started_run: Option<&'a str>,
    /// An earlier reply to it proposed work on a card that still waits: never a second card.
    pub proposed: bool,
}

/// Projects whose queue is being read now → "more came meanwhile".
pub(crate) type Draining = Mutex<HashMap<String, bool>>;

/// The project's drain slot: one reader per project, freed even when its turn fails or panics.
struct DrainSlot<'a> {
    draining: &'a Draining,
    project: String,
    held: bool,
}

impl<'a> DrainSlot<'a> {
    /// Takes the slot; `None` when it is taken, whose holder then goes round again.
    fn take(draining: &'a Draining, project: &str) -> Option<Self> {
        let mut map = lock(draining);
        if let Some(again) = map.get_mut(project) {
            *again = true;
            return None;
        }
        map.insert(project.to_owned(), false);
        Some(Self {
            draining,
            project: project.to_owned(),
            held: true,
        })
    }

    /// Frees the slot unless more came since the queue was last read. One step under the
    /// lock: a call that arrives either goes round again here or finds the slot free.
    fn finish(&mut self) -> bool {
        let mut map = lock(self.draining);
        if let Some(again @ true) = map.get_mut(&self.project) {
            *again = false;
            return false;
        }
        map.remove(&self.project);
        self.held = false;
        true
    }
}

impl Drop for DrainSlot<'_> {
    fn drop(&mut self) {
        if self.held {
            lock(self.draining).remove(&self.project);
        }
    }
}

/// Records a change to a queued message: ids and state only, never its text.
fn queue_changed(tx: &Connection, project: &str, queue_id: &str, state: &str) -> Result<()> {
    ev(
        "ORC.QUEUE.CHANGED",
        json!({"projectId": project, "queueId": queue_id, "state": state}),
    )
    .tag("projectId", project)
    .emit(tx)
}

fn item_state(tx: &Connection, project: &str, queue_id: &str) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT state FROM chat_queue WHERE project_id = ?1 AND queue_id = ?2",
            [project, queue_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// The refusal for a message that can no longer change.
fn not_waiting(state: Option<String>) -> WorkflowError {
    let (code, done) = match state.as_deref() {
        None => return WorkflowError::not_found("No queued message with that id in this project."),
        Some("picked") => ("CHAT.QUEUE.PICKED", "picked it up"),
        Some("removed") => ("CHAT.QUEUE.REMOVED", "removed it"),
        Some(_) => ("CHAT.QUEUE.READ", "read it"),
    };
    WorkflowError::coded(
        ErrorCode::Conflict,
        code,
        format!("This message can no longer be changed: Tamma has already {done}."),
    )
}

/// The refusal for anyone `orc.chat` would not take as the person.
fn person_only() -> WorkflowError {
    WorkflowError::coded(
        ErrorCode::InvalidRequest,
        "CHAT.QUEUE.PERSON_ONLY",
        "Only the person who wrote this message can change it, in Tamma Desktop.",
    )
}

/// Takes the pause off `project`'s queue, and tells the app so that its banner goes.
fn unpause(tx: &Connection, project: &str) -> Result<()> {
    let lifted = tx.execute(
        "DELETE FROM chat_queue_paused WHERE project_id = ?1",
        [project],
    )?;
    if lifted == 0 {
        return Ok(());
    }
    ev(
        "ORC.QUEUE.CHANGED",
        json!({"projectId": project, "state": "resumed"}),
    )
    .tag("projectId", project)
    .emit(tx)
}

/// Why `project`'s queue is paused, and whether it goes on by itself once an account is back.
fn pause(conn: &Connection, project: &str) -> Result<Option<(String, bool)>> {
    Ok(conn
        .query_row(
            "SELECT failure, resumes_itself FROM chat_queue_paused WHERE project_id = ?1",
            [project],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// The person's own words are theirs to change, take back or have read again: refused for
/// anyone `orc.chat` would not take as the person.
fn own_words(tx: &Connection, p: &ItemParams, person_verified: bool) -> Result<()> {
    let theirs: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_queue
         WHERE project_id = ?1 AND queue_id = ?2 AND person = 1)",
        [&p.project_id, &p.queue_id],
        |r| r.get(0),
    )?;
    if theirs && !person_verified {
        return Err(person_only());
    }
    Ok(())
}

/// Refuses one more waiting message when the project already holds the most it may; else how
/// many wait.
fn room(tx: &Connection, project: &str) -> Result<usize> {
    let ahead = waiting_count(tx, project)?;
    if ahead >= MAX_WAITING {
        return Err(WorkflowError::coded(
            ErrorCode::Conflict,
            "CHAT.QUEUE.FULL",
            format!("{MAX_WAITING} messages are already waiting in this project. Remove one or wait until Tamma reads them."),
        )
        // The app says the limit in the person's language, from here.
        .with_data(json!({"code": "CHAT.QUEUE.FULL", "limit": MAX_WAITING})));
    }
    Ok(ahead)
}

fn waiting_count(tx: &Connection, project: &str) -> Result<usize> {
    let n: i64 = tx.query_row(
        "SELECT COUNT(*) FROM chat_queue WHERE project_id = ?1 AND state = 'waiting'",
        [project],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

fn opt_json(raw: Option<String>) -> Option<Value> {
    raw.and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| !v.is_null())
}

impl Workflows {
    /// Installs the host's runner for chat queues (the daemon drains each project off the
    /// request path).
    pub fn set_chat_queue_runner(&self, runner: ChatQueueRunner) {
        *lock(&self.chat_queue_runner) = Some(runner);
    }

    /// Installs how the queue learns that the host is stopping.
    pub fn set_chat_queue_stopping(&self, stopping: ChatQueueStopping) {
        *lock(&self.chat_queue_stopping) = Some(stopping);
    }

    fn chat_queue_stopping(&self) -> bool {
        let stopping = lock(&self.chat_queue_stopping).clone();
        stopping.is_some_and(|f| f())
    }

    /// Starts reading `project`'s queue: through the host's runner, else here.
    fn chat_queue_kick(&self, project: &str) {
        let runner = lock(&self.chat_queue_runner).clone();
        match runner {
            Some(run) => run(project.to_owned()),
            None => {
                if let Err(e) = self.orc_queue_drain(project) {
                    tracing::warn!(project, error = %e, "chat queue drain failed");
                }
            }
        }
    }

    /// `orc.queue.enqueue {project_id?, text, attachments?, command_id?, model?, options?}`:
    /// stores one chat message at once and returns its place in the queue. The same
    /// `command_id` again returns the message already stored; with other words, files, model or
    /// options it is refused, and so is one whose message the person removed since: nothing is
    /// stored then, and the caller must not take it as sent.
    /// `root` and `person_verified` are what `orc.chat` takes from the caller's session; the
    /// turn uses them as given here.
    pub fn orc_queue_enqueue(
        &self,
        raw: Value,
        principal: &str,
        root: Option<(String, String)>,
        person_verified: bool,
    ) -> Result<Value> {
        let attachments_raw = raw.get("attachments").cloned();
        let p: EnqueueParams = crate::docs::parse(raw)?;
        let text = bounded_chat_input(&p.text, &p.attachments)?;
        let project = p.project_id.unwrap_or_else(|| DEFAULT_PROJECT.into());
        stable_id("project_id", &project)?;
        if let Some(cid) = &p.command_id {
            stable_id("command_id", cid)?;
        }
        let attachments = attachments_raw
            .filter(|_| !p.attachments.is_empty())
            .map(|v| serde_json::to_string(&v))
            .transpose()?;
        let model = p.model.as_ref().map(serde_json::to_string).transpose()?;
        let options = p.options.as_ref().map(serde_json::to_string).transpose()?;
        let person = person_verified && crate::done_gates::by_person(principal);
        let root_path = root.map(|(_, path)| path);
        // Refused at Send, as `orc.chat` refuses it, rather than stored to fail later.
        if let Some(path) = root_path.as_deref().map(std::path::Path::new) {
            if !self.without_git(path) {
                self.require_git_identity(path)?;
            }
        }
        // What was sent, whatever the message is changed to while it waits.
        let digest = RequestDigest::compute(
            "orc.queue.enqueue",
            &json!({"text": text, "attachments": attachments, "model": model, "options": options}),
        );
        let now = self.now();
        let out = self.tx(|tx| {
            if let Some(cid) = &p.command_id {
                let known: Option<(String, String, String)> = tx
                    .query_row(
                        "SELECT queue_id, state, digest FROM chat_queue WHERE project_id = ?1 AND command_id = ?2",
                        [project.as_str(), cid.as_str()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if let Some((queue_id, state, stored)) = known {
                    if stored != digest.as_str() {
                        return Err(WorkflowError::coded(
                            ErrorCode::CommandIdReuse,
                            "CHAT.QUEUE.COMMAND_REUSED",
                            "This command_id already sent another message.",
                        ));
                    }
                    if state == "removed" {
                        return Err(not_waiting(Some(state)));
                    }
                    return Ok(json!({"project_id": project, "queue_id": queue_id, "state": state, "replayed": true}));
                }
            }
            let ahead = room(tx, &project)?;
            let written = Written::now(tx, &project)?;
            let queue_id = new_id();
            tx.execute(
                "INSERT INTO chat_queue (queue_id, project_id, command_id, digest, text, attachments,
                    model, options, author, person, root_path, state, seen_seq, seen_waits,
                    created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'waiting', ?12, ?13, ?14, ?14)",
                params![
                    queue_id, project, p.command_id, digest.as_str(), text, attachments, model,
                    options, principal, person, root_path, written.seen_seq,
                    written.encode_waits()?, now
                ],
            )?;
            queue_changed(tx, &project, &queue_id, "waiting")?;
            Ok(json!({"project_id": project, "queue_id": queue_id, "state": "waiting", "position": ahead + 1, "replayed": false}))
        })?;
        self.chat_queue_kick(&project);
        Ok(out)
    }

    /// `orc.queue.edit {project_id, queue_id, text, seen?}`: changes a message Tamma has not
    /// picked up (or one it could not read). Refused once it is picked up. The new words were
    /// written with `seen` in view: what `orc.queue.list` gave when the person opened the
    /// message to change it. Without it they are as old as the message.
    pub fn orc_queue_edit(&self, raw: Value, person_verified: bool) -> Result<Value> {
        let p: ItemParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        let text = p
            .text
            .as_deref()
            .ok_or_else(|| WorkflowError::invalid("Missing text"))?;
        let now = self.now();
        self.tx(|tx| {
            own_words(tx, &p, person_verified)?;
            let attachments: Option<Option<String>> = tx
                .query_row(
                    "SELECT attachments FROM chat_queue WHERE project_id = ?1 AND queue_id = ?2",
                    [&p.project_id, &p.queue_id],
                    |r| r.get(0),
                )
                .optional()?;
            let has_files = attachments.flatten().is_some();
            // An attachment-only message may be left without text; any other needs some.
            let text = if has_files {
                chat_text(text)?
            } else {
                bounded_chat_input(text, &[])?
            };
            let seen = Written::then(tx, &p.project_id, p.seen.as_deref())?;
            let waits = seen.as_ref().map(Written::encode_waits).transpose()?;
            let n = tx.execute(
                "UPDATE chat_queue SET text = ?3, seen_seq = COALESCE(?4, seen_seq),
                    seen_waits = COALESCE(?5, seen_waits), updated_at = ?6
                 WHERE project_id = ?1 AND queue_id = ?2 AND state IN ('waiting', 'failed', 'interrupted')",
                params![p.project_id, p.queue_id, text, seen.map(|w| w.seen_seq), waits, now],
            )?;
            if n != 1 {
                return Err(not_waiting(item_state(tx, &p.project_id, &p.queue_id)?));
            }
            let state = item_state(tx, &p.project_id, &p.queue_id)?.unwrap_or_default();
            queue_changed(tx, &p.project_id, &p.queue_id, &state)?;
            Ok(json!({"project_id": p.project_id, "queue_id": p.queue_id, "state": state}))
        })
    }

    /// `orc.queue.remove {project_id, queue_id}`: takes back a message Tamma has not picked up
    /// (or dismisses one it could not read). Refused once it is picked up.
    pub fn orc_queue_remove(&self, raw: Value, person_verified: bool) -> Result<Value> {
        let p: ItemParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        let now = self.now();
        self.tx(|tx| {
            own_words(tx, &p, person_verified)?;
            let n = tx.execute(
                "UPDATE chat_queue SET state = 'removed', text = '', attachments = NULL, updated_at = ?3
                 WHERE project_id = ?1 AND queue_id = ?2 AND state IN ('waiting', 'failed', 'interrupted')",
                params![p.project_id, p.queue_id, now],
            )?;
            if n != 1 {
                return Err(not_waiting(item_state(tx, &p.project_id, &p.queue_id)?));
            }
            queue_changed(tx, &p.project_id, &p.queue_id, "removed")?;
            Ok(json!({"project_id": p.project_id, "queue_id": p.queue_id, "state": "removed"}))
        })
    }

    /// `orc.queue.send_again {project_id, queue_id}`: a message Tamma could not read (it
    /// failed, or its turn was cut off) waits again, as the person chose. These are the words
    /// they wrote then: they answer nothing posted since. It keeps its command id, so a late
    /// retry of the first send is still the same message. A paused queue goes on with it.
    pub fn orc_queue_send_again(&self, raw: Value, person_verified: bool) -> Result<Value> {
        let p: ItemParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        let now = self.now();
        let out = self.tx(|tx| {
            own_words(tx, &p, person_verified)?;
            room(tx, &p.project_id)?;
            // A new turn of its own: the old turn id belongs to the turn that was cut off.
            let n = tx.execute(
                "UPDATE chat_queue SET state = 'waiting', turn_id = NULL, failure = NULL,
                    updated_at = ?3
                 WHERE project_id = ?1 AND queue_id = ?2 AND state IN ('failed', 'interrupted')",
                params![p.project_id, p.queue_id, now],
            )?;
            if n != 1 {
                return Err(match item_state(tx, &p.project_id, &p.queue_id)? {
                    None => {
                        WorkflowError::not_found("No queued message with that id in this project.")
                    }
                    Some(_) => WorkflowError::conflict(
                        "Only a message Tamma could not read can be sent again.",
                    ),
                });
            }
            unpause(tx, &p.project_id)?;
            queue_changed(tx, &p.project_id, &p.queue_id, "waiting")?;
            Ok(json!({"project_id": p.project_id, "queue_id": p.queue_id, "state": "waiting"}))
        })?;
        self.chat_queue_kick(&p.project_id);
        Ok(out)
    }

    /// `orc.queue.list {project_id}`: the messages the person still sees in the queue, oldest
    /// first: waiting, being read, and those Tamma could not read: the code of why
    /// (`failure`), and whether the reply that failed started a run that is still open
    /// (`started`). `paused` is why the waiting ones wait, if they do; `resumes_itself`,
    /// whether they go on without the person. `seen` is what there is to see now, for
    /// `orc.queue.edit`.
    pub fn orc_queue_list(&self, raw: Value) -> Result<Value> {
        let p: ProjectParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        self.read(|c| {
            let mut stmt = c.prepare(&list_sql())?;
            let items = stmt
                .query_map([&p.project_id], |r| {
                    let names: Vec<Value> = opt_json(r.get(3)?)
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|a| a["name"].as_str().map(|n| json!(n)))
                        .collect();
                    Ok(json!({
                        "queue_id": r.get::<_, String>(0)?,
                        "command_id": r.get::<_, Option<String>>(1)?,
                        "text": r.get::<_, String>(2)?,
                        "attachments": names,
                        "state": r.get::<_, String>(4)?,
                        "failure": r.get::<_, Option<String>>(5)?,
                        "created_at": r.get::<_, String>(6)?,
                        "started": r.get::<_, bool>(7)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let (paused, resumes_itself) = pause(c, &p.project_id)?.unzip();
            let seen = serde_json::to_string(&Written::now(c, &p.project_id)?)?;
            Ok(
                json!({"project_id": p.project_id, "items": items, "paused": paused,
                "resumes_itself": resumes_itself, "seen": seen}),
            )
        })
    }

    /// `orc.queue.resume {project_id}`: the person has a paused queue read on now, whether or
    /// not Tamma can tell that the cause is over.
    pub fn orc_queue_resume(&self, raw: Value, person_verified: bool) -> Result<Value> {
        let p: ProjectParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        if !person_verified {
            return Err(person_only());
        }
        self.tx(|tx| unpause(tx, &p.project_id))?;
        self.chat_queue_kick(&p.project_id);
        Ok(json!({"project_id": p.project_id}))
    }

    /// Whether `project`'s queue stays paused; lifts the pause when an account can answer
    /// again. Only a pause during which none could is lifted here: where Tamma cannot tell that
    /// the cause is over, looking would cost one message each time.
    fn chat_queue_stays_paused(&self, project: &str) -> Result<bool> {
        match self.read(|c| pause(c, project))? {
            None => return Ok(false),
            Some((_, true)) if self.chat_can_answer(project) => {}
            Some(_) => return Ok(true),
        }
        self.tx(|tx| unpause(tx, project))?;
        Ok(false)
    }

    /// Whether an account can answer the next message of `project`'s queue now.
    fn chat_can_answer(&self, project: &str) -> bool {
        let pick: Option<String> = self
            .read(|c| {
                Ok(c.query_row(
                    "SELECT model FROM chat_queue WHERE project_id = ?1 AND state = 'waiting'
                     ORDER BY seq LIMIT 1",
                    [project],
                    |r| r.get(0),
                )
                .optional()?
                .flatten())
            })
            .unwrap_or_default();
        self.cfg.ports.chat.can_answer(&crate::ports::ChatRequest {
            approval_policy: Default::default(),
            cwd: None,
            message_id: String::new(),
            project_id: project.to_owned(),
            prompt: String::new(),
            text: String::new(),
            allowed_tools: None,
            workflow_id: None,
            run_id: None,
            model: pick.and_then(|m| serde_json::from_str(&m).ok()),
            options: None,
            strict_pin: false,
            private_folder: false,
            require_approval_gate: false,
        })
    }

    /// Reads `project`'s queue until it is empty, one message and one turn at a time. A second
    /// call while one runs returns at once; the running one goes round again for what it
    /// brought. Once the host is stopping nothing more is picked up. Returns the turns this
    /// call ran.
    pub fn orc_queue_drain(&self, project: &str) -> Result<usize> {
        stable_id("project_id", project)?;
        let Some(mut slot) = DrainSlot::take(&self.chat_queue_draining, project) else {
            return Ok(0);
        };
        let mut turns = 0;
        while !self.chat_queue_stopping() {
            let read = self
                .chat_queue_next(project)
                .and_then(|next| next.map(|m| self.chat_queue_run(&m)).transpose());
            match read {
                Ok(Some(go_on)) => {
                    turns += 1;
                    if !go_on {
                        break;
                    }
                }
                Ok(None) => {
                    if slot.finish() {
                        break;
                    }
                }
                // What came meanwhile is still read, and the message left picked is settled
                // first; else the next send, or the next start, settles it.
                Err(e) => {
                    if slot.finish() {
                        return Err(e);
                    }
                    tracing::warn!(project, error = %e, "chat queue goes round again");
                }
            }
        }
        Ok(turns)
    }

    /// The next turn's message: one left picked (its turn ended before it settled), else the
    /// oldest waiting one, claimed `waiting → picked` here unless the queue is paused.
    fn chat_queue_next(&self, project: &str) -> Result<Option<Picked>> {
        let paused = self.chat_queue_stays_paused(project)?;
        let now = self.now();
        self.tx(|tx| {
            let next = tx
                .query_row(&next_sql(), params![project, paused], |r| {
                    Ok((
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        [
                            ("attachments", r.get::<_, Option<String>>(4)?),
                            ("model", r.get::<_, Option<String>>(5)?),
                            ("options", r.get::<_, Option<String>>(6)?),
                        ],
                        Picked {
                            queue_id: r.get(0)?,
                            turn_id: String::new(),
                            project: project.to_owned(),
                            raw: Value::Null,
                            author: r.get(7)?,
                            person: r.get(8)?,
                            root_path: r.get(9)?,
                            written: {
                                let (waits, ambiguous_when_written) =
                                    Written::decode_waits(&r.get::<_, String>(11)?);
                                Written {
                                    seen_seq: r.get(10)?,
                                    waits,
                                    ambiguous_when_written,
                                }
                            },
                            started_run: r.get(12)?,
                            proposed: r.get(13)?,
                        },
                    ))
                })
                .optional()?;
            let Some((turn_id, command_id, text, more, mut message)) = next else {
                return Ok(None);
            };
            message.turn_id = match turn_id {
                Some(left) => left,
                None => {
                    // The turn takes the message's own command id, unless a turn had it: this
                    // message's before it was sent again, or another project's.
                    let taken: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM chat_queue WHERE turn_id = ?1)
                             OR EXISTS(SELECT 1 FROM orc_messages WHERE correlation_id = ?1
                                       AND channel = 'chat' AND kind = 'user')",
                        [&command_id],
                        |r| r.get(0),
                    )?;
                    let id = command_id.filter(|_| !taken).unwrap_or_else(new_id);
                    tx.execute(
                        "UPDATE chat_queue SET state = 'picked', turn_id = ?2, updated_at = ?3
                         WHERE queue_id = ?1 AND state = 'waiting'",
                        params![message.queue_id, id, now],
                    )?;
                    queue_changed(tx, project, &message.queue_id, "picked")?;
                    id
                }
            };
            message.raw =
                json!({"project_id": project, "text": text, "command_id": message.turn_id});
            for (key, value) in more {
                if let Some(value) = opt_json(value) {
                    message.raw[key] = value;
                }
            }
            Ok(Some(message))
        })
    }

    /// Runs one message's turn and settles it. A message already in the chat had its turn cut
    /// off: a finished one keeps its outcome, any other is never run again. Returns whether the
    /// queue goes on: not once the host is stopping.
    fn chat_queue_run(&self, m: &Picked) -> Result<bool> {
        let recorded: bool = self.read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM orc_messages
                 WHERE correlation_id = ?1 AND project_id = ?2 AND channel = 'chat' AND kind = 'user')",
                [&m.turn_id, &m.project],
                |r| r.get(0),
            )?)
        })?;
        let turn = if recorded {
            self.read(|c| receipt_lookup(c, "orc.chat", &m.turn_id, &m.raw))
                .map(|(_, finished)| finished)
        } else {
            let root = m.root_path.clone().map(|path| (m.project.clone(), path));
            // A turn that breaks must not leave its message being read for good.
            catch_unwind(AssertUnwindSafe(|| {
                self.orc_project_chat_written(
                    m.raw.clone(),
                    &m.author,
                    root,
                    m.person,
                    Some(Queued {
                        queue_id: &m.queue_id,
                        written: &m.written,
                        started_run: m.started_run.as_deref(),
                        proposed: m.proposed,
                    }),
                )
            }))
            .map_or(Ok(None), |turn| turn.map(Some))
        };
        let failure = match &turn {
            Ok(Some(answer)) if answer["unavailable"] == true => {
                Some(answer["failure"].as_str().unwrap_or(OTHER))
            }
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(project = m.project, error = %e, "a queued message was not answered");
                Some(e.stable_code().unwrap_or(OTHER))
            }
        };
        let refused = failure == Some(tamma_providers::turns::DAEMON_STOPPING);
        let (state, failure) = match failure {
            Some(code) if !refused && !self.chat_queue_stopping() => ("failed", Some(code)),
            None if matches!(turn, Ok(Some(_))) => ("done", None),
            _ => ("interrupted", None),
        };
        // The outage ends by itself only if Tamma can see now that no account can answer, and so
        // will see when one can. A safety floor: where it cannot see that, looking would spend a
        // message each minute, so the person says when.
        let resumes_itself = failure
            .filter(|code| outage(code))
            .map(|_| !self.chat_can_answer(&m.project));
        let settle = || self.chat_queue_settle(m, state, failure, resumes_itself);
        let mut wait = SETTLE_PAUSE;
        for _ in 1..SETTLE_TRIES {
            match settle() {
                Ok(()) => return Ok(!refused),
                Err(e) => {
                    tracing::warn!(project = m.project, error = %e, "a read message was not settled; trying again")
                }
            }
            std::thread::sleep(wait);
            wait *= 2;
        }
        settle()?;
        Ok(!refused)
    }

    /// Records how a read message ended. Only an answered one gives up its text and files; one
    /// that is not answered keeps the run its reply started, if any. `resumes_itself` pauses
    /// the rest of the queue for an outage.
    fn chat_queue_settle(
        &self,
        m: &Picked,
        state: &str,
        failure: Option<&str>,
        resumes_itself: Option<bool>,
    ) -> Result<()> {
        self.cfg.faults.hit("orc.queue.settle")?;
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE chat_queue SET state = ?2, failure = ?3, updated_at = ?4,
                    text = CASE ?2 WHEN 'done' THEN '' ELSE text END,
                    attachments = CASE ?2 WHEN 'done' THEN NULL ELSE attachments END
                 WHERE queue_id = ?1 AND state = 'picked'",
                params![m.queue_id, state, failure, now],
            )?;
            if let Some(resumes_itself) = resumes_itself {
                tx.execute(
                    "INSERT OR REPLACE INTO chat_queue_paused (project_id, failure, resumes_itself)
                     VALUES (?1, ?2, ?3)",
                    params![m.project, failure, resumes_itself],
                )?;
            }
            queue_changed(tx, &m.project, &m.queue_id, state)
        })
    }

    /// Reads again every project with messages waiting or left picked: after a restart, and
    /// every minute, when a paused queue finds that an account is back and a message whose end
    /// a database error kept from being written is settled. Returns how many projects it
    /// started.
    pub fn chat_queue_tick(&self) -> Result<usize> {
        let projects: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT project_id FROM chat_queue WHERE state IN ('waiting', 'picked')
                 ORDER BY project_id",
            )?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(rows)
        })?;
        for project in &projects {
            self.chat_queue_kick(project);
        }
        Ok(projects.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #980 fourth review: the run or card a message's earlier reply made is found by index,
    /// never by reading every run and every chat message for each row.
    #[test]
    fn the_work_an_earlier_reply_made_is_found_by_index() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-12-01").unwrap();
        let plan = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> String {
            conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map(params, |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n")
        };
        for plan in [
            plan(&list_sql(), &[&"proj"]),
            plan(&next_sql(), &[&"proj", &false]),
        ] {
            assert!(
                plan.contains("SEARCH w USING INDEX workflows_by_queued_message (<expr>=?)"),
                "{plan}"
            );
            assert!(!plan.contains("SCAN w"), "{plan}");
            assert!(!plan.contains("SCAN m"), "{plan}");
        }
        let next = plan(&next_sql(), &[&"proj", &false]);
        assert!(
            next.contains("SEARCH m USING INDEX start_proposals_by_queued_message (<expr>=?)"),
            "{next}"
        );
    }

    #[test]
    fn a_send_as_the_queue_empties_always_finds_a_reader() {
        let draining = Draining::default();
        let mut slot = DrainSlot::take(&draining, "p").unwrap();
        // More came while it read: the holder goes round again.
        assert!(DrainSlot::take(&draining, "p").is_none());
        assert!(!slot.finish());
        assert!(slot.finish());
        // It has decided to stop: a send now reads for itself, even before the slot drops, and
        // that drop does not take the new reader's slot away.
        let next = DrainSlot::take(&draining, "p").unwrap();
        drop(slot);
        assert!(DrainSlot::take(&draining, "p").is_none());
        drop(next);
        // A reader that failed frees the slot; another project's slot is its own.
        let one = DrainSlot::take(&draining, "p").unwrap();
        assert!(DrainSlot::take(&draining, "other").is_some());
        drop(one);
        assert!(DrainSlot::take(&draining, "p").is_some());
    }
}
