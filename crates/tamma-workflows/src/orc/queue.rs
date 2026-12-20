//! The project chat's message queue (#976 A): what the person sends is stored at once, in
//! order, and read by the Orchestrator one turn at a time per project, so Send never waits on
//! a reply and never on another project.
//!
//! Code here holds only the primitives (enqueue, edit, remove, send again, list, and the
//! per-project drain) and fail-closed floors: at most [`MAX_WAITING`] waiting messages per
//! project, the chat's own size limits per message and per turn, and durability. The drain
//! reads everything waiting together, oldest first, up to those floors; any other batching
//! or routing rule belongs to the `chat.message.route` flow, never to code here.
//!
//! A message moves `waiting → picked → done | failed | interrupted`, or `waiting → removed`.
//! Edit, remove and the claim that picks a message up are each one conditional update in one
//! transaction, so exactly one of them wins. A turn cut off by a restart is never run again:
//! the effects a turn has (a started run, a start card, an answer) are not keyed to the
//! message, so a second turn could repeat them. It shows as `interrupted` until the person
//! sends it again or removes it. Once a message is read (the chat has it) or removed, the
//! queue keeps its id and state but not its text or files.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    bounded_chat_input, ChatAttachmentInput, DEFAULT_PROJECT, MAX_CHAT_ATTACHMENTS,
    MAX_CHAT_ATTACHMENTS_TOTAL_BYTES, MAX_TEXT_CHARS,
};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{lock, new_id, receipt_lookup, stable_id, Workflows};

/// Waiting messages one project may hold. More are refused: the person sees why, nothing is
/// dropped.
pub const MAX_WAITING: usize = 50;

/// How often the write that settles a read message is tried before its reader gives up.
pub const SETTLE_TRIES: u32 = 4;

/// Why an interrupted message was not read again.
const INTERRUPTED: &str =
    "Tamma restarted while it was answering this message. Send it again to have it read.";

/// What the reasons of a failed message are cut to.
const REASON_CHARS: usize = 300;

/// Runs a project's queue off the request path (installed by the host). Without one, the
/// queue is drained inside the call that filled it.
pub type ChatQueueRunner = Arc<dyn Fn(String) + Send + Sync>;

/// Schema 20 ([`crate::db`]).
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chat_queue (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    queue_id TEXT NOT NULL UNIQUE,
    project_id TEXT NOT NULL,
    command_id TEXT,
    text TEXT NOT NULL,
    attachments TEXT,
    model TEXT,
    options TEXT,
    author TEXT NOT NULL,
    person INTEGER NOT NULL,
    root_path TEXT,
    state TEXT NOT NULL,
    batch_id TEXT,
    reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS chat_queue_by_project ON chat_queue(project_id, state, seq);
CREATE UNIQUE INDEX IF NOT EXISTS chat_queue_by_command
    ON chat_queue(project_id, command_id) WHERE command_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS chat_queue_batches (
    batch_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    raw TEXT NOT NULL,
    author TEXT NOT NULL,
    person INTEGER NOT NULL,
    root_path TEXT,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL
);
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
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    project_id: String,
}

/// One waiting message, as the batch reads it.
struct Waiting {
    queue_id: String,
    command_id: Option<String>,
    text: String,
    attachments: Vec<Value>,
    attachment_bytes: usize,
    model: Option<Value>,
    options: Option<Value>,
    author: String,
    person: bool,
    root_path: Option<String>,
}

/// The messages one turn reads.
struct Batch {
    batch_id: String,
    project: String,
    raw: Value,
    author: String,
    person: bool,
    root_path: Option<String>,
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
    match state {
        None => WorkflowError::not_found("No queued message with that id in this project."),
        Some(s) => WorkflowError::conflict(format!(
            "This message can no longer be changed: Tamma has already {}.",
            match s.as_str() {
                "picked" => "picked it up",
                "removed" => "removed it",
                _ => "read it",
            }
        )),
    }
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

/// The waiting messages of `project`, oldest first.
fn waiting(tx: &Connection, project: &str) -> Result<Vec<Waiting>> {
    let mut stmt = tx.prepare(
        "SELECT queue_id, command_id, text, attachments, model, options, author, person, root_path
         FROM chat_queue WHERE project_id = ?1 AND state = 'waiting' ORDER BY seq",
    )?;
    let rows = stmt
        .query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, bool>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(
            |(queue_id, command_id, text, attachments, model, options, author, person, root)| {
                let attachments: Vec<Value> = opt_json(attachments)
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default();
                let attachment_bytes = attachments
                    .iter()
                    .map(|a| a["content"].as_str().map_or(0, str::len))
                    .sum();
                Waiting {
                    queue_id,
                    command_id,
                    text,
                    attachments,
                    attachment_bytes,
                    model: opt_json(model),
                    options: opt_json(options),
                    author,
                    person,
                    root_path: root,
                }
            },
        )
        .collect())
}

/// How many of the oldest waiting messages one turn reads: all of them, oldest first, until
/// the next would change who is speaking or where, or take the turn over the chat's limits
/// for one message (text, attachment count, attachment bytes). Never none.
fn batch_len(rows: &[Waiting]) -> usize {
    let Some(first) = rows.first() else {
        return 0;
    };
    let (mut chars, mut files, mut bytes) = (0usize, 0usize, 0usize);
    let mut n = 0;
    for row in rows {
        let row_chars = row.text.chars().count();
        let sep = if chars > 0 && row_chars > 0 { 2 } else { 0 };
        let fits = row.author == first.author
            && row.person == first.person
            && row.root_path == first.root_path
            && chars + sep + row_chars <= MAX_TEXT_CHARS
            && files + row.attachments.len() <= MAX_CHAT_ATTACHMENTS
            && bytes + row.attachment_bytes <= MAX_CHAT_ATTACHMENTS_TOTAL_BYTES;
        if n > 0 && !fits {
            break;
        }
        chars += sep + row_chars;
        files += row.attachments.len();
        bytes += row.attachment_bytes;
        n += 1;
    }
    n
}

impl Workflows {
    /// Installs the host's runner for chat queues (the daemon drains each project off the
    /// request path).
    pub fn set_chat_queue_runner(&self, runner: ChatQueueRunner) {
        *lock(&self.chat_queue_runner) = Some(runner);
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
    /// `command_id` again returns the message already stored. `root` and `person_verified` are
    /// what `orc.chat` takes from the caller's session; the turn uses them as given here.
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
        let now = self.now();
        let out = self.tx(|tx| {
            if let Some(cid) = &p.command_id {
                let known: Option<(String, String)> = tx
                    .query_row(
                        "SELECT queue_id, state FROM chat_queue WHERE project_id = ?1 AND command_id = ?2",
                        [project.as_str(), cid.as_str()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((queue_id, state)) = known {
                    return Ok(json!({"project_id": project, "queue_id": queue_id, "state": state, "replayed": true}));
                }
            }
            let ahead = waiting_count(tx, &project)?;
            if ahead >= MAX_WAITING {
                return Err(WorkflowError::conflict(format!(
                    "{MAX_WAITING} messages are already waiting in this project. Remove one or wait until Tamma reads them."
                )));
            }
            let queue_id = new_id();
            tx.execute(
                "INSERT INTO chat_queue (queue_id, project_id, command_id, text, attachments, model,
                    options, author, person, root_path, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'waiting', ?11, ?11)",
                params![
                    queue_id, project, p.command_id, text, attachments, model, options,
                    principal, person, root_path, now
                ],
            )?;
            queue_changed(tx, &project, &queue_id, "waiting")?;
            Ok(json!({"project_id": project, "queue_id": queue_id, "state": "waiting", "position": ahead + 1, "replayed": false}))
        })?;
        self.chat_queue_kick(&project);
        Ok(out)
    }

    /// `orc.queue.edit {project_id, queue_id, text}`: changes a message Tamma has not picked
    /// up (or one it could not read). Refused once it is picked up.
    pub fn orc_queue_edit(&self, raw: Value) -> Result<Value> {
        let p: ItemParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        let text = p
            .text
            .as_deref()
            .ok_or_else(|| WorkflowError::invalid("Missing text"))?;
        let now = self.now();
        self.tx(|tx| {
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
                let t = text.trim();
                if t.contains('\0') || t.chars().count() > MAX_TEXT_CHARS {
                    return Err(WorkflowError::invalid(format!(
                        "`text` must be at most {MAX_TEXT_CHARS} characters"
                    )));
                }
                t.to_owned()
            } else {
                bounded_chat_input(text, &[])?
            };
            let n = tx.execute(
                "UPDATE chat_queue SET text = ?3, updated_at = ?4
                 WHERE project_id = ?1 AND queue_id = ?2 AND state IN ('waiting', 'failed', 'interrupted')",
                params![p.project_id, p.queue_id, text, now],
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
    pub fn orc_queue_remove(&self, raw: Value) -> Result<Value> {
        let p: ItemParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        let now = self.now();
        self.tx(|tx| {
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
    /// failed, or a restart cut its turn off) waits again, as the person chose.
    pub fn orc_queue_send_again(&self, raw: Value) -> Result<Value> {
        let p: ItemParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        let now = self.now();
        let out = self.tx(|tx| {
            if waiting_count(tx, &p.project_id)? >= MAX_WAITING {
                return Err(WorkflowError::conflict(format!(
                    "{MAX_WAITING} messages are already waiting in this project."
                )));
            }
            // A new turn of its own: the old command id belongs to the turn that was cut off.
            let n = tx.execute(
                "UPDATE chat_queue SET state = 'waiting', batch_id = NULL, reason = NULL,
                    command_id = NULL, updated_at = ?3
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
            queue_changed(tx, &p.project_id, &p.queue_id, "waiting")?;
            Ok(json!({"project_id": p.project_id, "queue_id": p.queue_id, "state": "waiting"}))
        })?;
        self.chat_queue_kick(&p.project_id);
        Ok(out)
    }

    /// `orc.queue.list {project_id}`: the messages the person still sees in the queue, oldest
    /// first: waiting, being read, and those Tamma could not read (with why).
    pub fn orc_queue_list(&self, raw: Value) -> Result<Value> {
        let p: ListParams = crate::docs::parse(raw)?;
        stable_id("project_id", &p.project_id)?;
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT queue_id, command_id, text, attachments, state, reason, created_at
                 FROM chat_queue
                 WHERE project_id = ?1 AND state IN ('waiting', 'picked', 'failed', 'interrupted')
                 ORDER BY seq",
            )?;
            let items = stmt
                .query_map([&p.project_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .map(
                    |(queue_id, command_id, text, attachments, state, reason, created_at)| {
                        let names: Vec<Value> = opt_json(attachments)
                            .and_then(|v| v.as_array().cloned())
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|a| a["name"].as_str().map(|n| json!(n)))
                            .collect();
                        json!({
                            "queue_id": queue_id, "command_id": command_id, "text": text,
                            "attachments": names, "state": state, "reason": reason,
                            "created_at": created_at,
                        })
                    },
                )
                .collect::<Vec<_>>();
            Ok(json!({"project_id": p.project_id, "items": items}))
        })
    }

    /// Reads `project`'s queue until it is empty, one turn at a time. A second call while one
    /// runs returns at once; the running one goes round again for what it brought. Returns the
    /// turns this call ran.
    pub fn orc_queue_drain(&self, project: &str) -> Result<usize> {
        stable_id("project_id", project)?;
        let Some(mut slot) = DrainSlot::take(&self.chat_queue_draining, project) else {
            return Ok(0);
        };
        let mut turns = 0;
        loop {
            match self.chat_queue_next(project)? {
                Some(batch) => {
                    self.chat_queue_run(&batch)?;
                    turns += 1;
                }
                None => {
                    if slot.finish() {
                        return Ok(turns);
                    }
                }
            }
        }
    }

    /// The next turn's messages: a batch left picked (its turn stopped before it settled),
    /// else the oldest waiting messages, claimed `waiting → picked` in one transaction.
    fn chat_queue_next(&self, project: &str) -> Result<Option<Batch>> {
        let now = self.now();
        self.tx(|tx| {
            let left: Option<(String, String, String, bool, Option<String>)> = tx
                .query_row(
                    "SELECT batch_id, raw, author, person, root_path FROM chat_queue_batches
                     WHERE project_id = ?1 AND state = 'picked' ORDER BY created_at, batch_id LIMIT 1",
                    [project],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            if let Some((batch_id, raw, author, person, root_path)) = left {
                return Ok(Some(Batch {
                    batch_id,
                    project: project.to_owned(),
                    raw: serde_json::from_str(&raw)?,
                    author,
                    person,
                    root_path,
                }));
            }
            let rows = waiting(tx, project)?;
            let rows = &rows[..batch_len(&rows)];
            let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
                return Ok(None);
            };
            // One message keeps its own command id, so the turn is the one the person sent;
            // not when another project's turn already has that id.
            let own_id = match rows {
                [one] => one.command_id.clone(),
                _ => None,
            };
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_queue_batches WHERE batch_id = ?1)",
                [&own_id],
                |r| r.get(0),
            )?;
            let batch_id = own_id.filter(|_| !taken).unwrap_or_else(new_id);
            let text = rows
                .iter()
                .map(|r| r.text.as_str())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            let mut raw = json!({"project_id": project, "text": text, "command_id": batch_id});
            let files: Vec<Value> = rows.iter().flat_map(|r| r.attachments.clone()).collect();
            if !files.is_empty() {
                raw["attachments"] = json!(files);
            }
            // The newest message's pick of account and model is the person's latest choice.
            if let Some(model) = &last.model {
                raw["model"] = model.clone();
            }
            if let Some(options) = &last.options {
                raw["options"] = options.clone();
            }
            tx.execute(
                "INSERT INTO chat_queue_batches (batch_id, project_id, raw, author, person, root_path, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'picked', ?7)",
                params![batch_id, project, serde_json::to_string(&raw)?, first.author, first.person, first.root_path, now],
            )?;
            for row in rows {
                let n = tx.execute(
                    "UPDATE chat_queue SET state = 'picked', batch_id = ?2, updated_at = ?3
                     WHERE queue_id = ?1 AND state = 'waiting'",
                    params![row.queue_id, batch_id, now],
                )?;
                if n != 1 {
                    return Err(WorkflowError::conflict("A queued message changed while it was picked up."));
                }
                queue_changed(tx, project, &row.queue_id, "picked")?;
            }
            Ok(Some(Batch {
                batch_id,
                project: project.to_owned(),
                raw,
                author: first.author.clone(),
                person: first.person,
                root_path: first.root_path.clone(),
            }))
        })
    }

    /// Runs one batch's turn and settles its messages. A batch whose message is already in
    /// the chat had its turn cut off: a finished one replays, any other is never run again.
    fn chat_queue_run(&self, b: &Batch) -> Result<()> {
        let recorded: bool = self.read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM orc_messages
                 WHERE correlation_id = ?1 AND project_id = ?2 AND channel = 'chat' AND kind = 'user')",
                [&b.batch_id, &b.project],
                |r| r.get(0),
            )?)
        })?;
        let (state, reason) = if recorded {
            let finished = self.read(|c| {
                Ok(receipt_lookup(c, "orc.chat", &b.batch_id, &b.raw)
                    .ok()
                    .and_then(|(_, previous)| previous)
                    .is_some())
            })?;
            if finished {
                ("done", None)
            } else {
                ("interrupted", Some(INTERRUPTED.to_owned()))
            }
        } else {
            let root = b.root_path.clone().map(|path| (b.project.clone(), path));
            match self.orc_project_chat_from(b.raw.clone(), &b.author, root, b.person) {
                Ok(_) => ("done", None),
                Err(e) => (
                    "failed",
                    Some(tamma_core::redact::sanitize(&e.message, REASON_CHARS)),
                ),
            }
        };
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE chat_queue_batches SET state = ?2, raw = '' WHERE batch_id = ?1",
                params![b.batch_id, state],
            )?;
            let ids: Vec<String> = tx
                .prepare("SELECT queue_id FROM chat_queue WHERE batch_id = ?1 AND state = 'picked' ORDER BY seq")?
                .query_map([&b.batch_id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            tx.execute(
                "UPDATE chat_queue SET state = ?2, reason = ?3, updated_at = ?4,
                    text = CASE ?2 WHEN 'done' THEN '' ELSE text END,
                    attachments = CASE ?2 WHEN 'done' THEN NULL ELSE attachments END
                 WHERE batch_id = ?1 AND state = 'picked'",
                params![b.batch_id, state, reason, now],
            )?;
            for id in &ids {
                queue_changed(tx, &b.project, id, state)?;
            }
            Ok(())
        })
    }

    /// Restart recovery: reads again every project with messages waiting or left picked.
    /// Returns how many projects it started.
    pub(crate) fn chat_queue_recover(&self) -> Result<usize> {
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

    fn row(author: &str, text: &str, files: usize, bytes: usize) -> Waiting {
        Waiting {
            queue_id: new_id(),
            command_id: None,
            text: text.to_owned(),
            attachments: vec![json!({}); files],
            attachment_bytes: bytes,
            model: None,
            options: None,
            author: author.to_owned(),
            person: true,
            root_path: None,
        }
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

    #[test]
    fn a_batch_reads_everything_waiting_up_to_the_chat_floors() {
        assert_eq!(batch_len(&[]), 0);
        let three = [
            row("a", "one", 0, 0),
            row("a", "two", 0, 0),
            row("a", "", 1, 10),
        ];
        assert_eq!(batch_len(&three), 3);
        // A change of author ends the batch.
        assert_eq!(batch_len(&[row("a", "x", 0, 0), row("b", "y", 0, 0)]), 1);
        // Text over the per-message limit, with the blank line between, ends it.
        let half = "x".repeat(MAX_TEXT_CHARS / 2);
        assert_eq!(
            batch_len(&[row("a", &half, 0, 0), row("a", &half, 0, 0)]),
            1
        );
        let fits = "x".repeat(MAX_TEXT_CHARS / 2 - 1);
        assert_eq!(
            batch_len(&[row("a", &fits, 0, 0), row("a", &fits, 0, 0)]),
            2
        );
        // So do too many files, or too many bytes.
        let files = [row("a", "", MAX_CHAT_ATTACHMENTS, 1), row("a", "", 1, 1)];
        assert_eq!(batch_len(&files), 1);
        let bytes = [
            row("a", "", 1, MAX_CHAT_ATTACHMENTS_TOTAL_BYTES),
            row("a", "", 1, 1),
        ];
        assert_eq!(batch_len(&bytes), 1);
        // The first message always goes, whatever it holds.
        let mut other = row("a", "x", 0, 0);
        other.person = false;
        assert_eq!(batch_len(&[row("a", "x", 0, 0), other]), 1);
    }
}
