//! Stop (#976 B): the person's Stop acts at once, without the model, whether pressed or typed.
//!
//! A reply ends in one of two ways, and one conditional update of the person's message decides
//! which: `recorded → handled` with the reply's own last write ([`finish_message`]), or
//! `recorded → stopped` here. Exactly one wins. The flag ([`ReplyStop`]) comes first, so the
//! turn begins nothing more; the record comes right after it, so a restart still shows the
//! message as stopped. If the record fails the person gets the error, and the turn, which saw
//! the flag, records the stop itself.
//!
//! A message that is only a stop word ([`STOP_WORDS`]) is a Stop: it never waits in the queue
//! and starts no turn. Code holds the primitive and that list; any further reading of what the
//! person means belongs to the `chat.message.route` flow.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use super::queue::queue_changed;
use super::{ensure_orc, record_message, submitted_message_text, OrcMessage};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::ports::ReplyStop;
use crate::service::{lock, new_id, stable_id, Workflows};

/// The words that, alone in a message, are a Stop. Spaces, punctuation and case do not count,
/// so `/stop` and `"Stop!"` are too.
pub const STOP_WORDS: &[&str] = &["stop", "توقف", "أوقف", "قف"];

/// What the runs' names in a notice are cut to.
const TITLE_CHARS: usize = 80;

/// Whether `text` is only a stop word.
pub(crate) fn is_stop(text: &str) -> bool {
    let word = text
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    STOP_WORDS.contains(&word.as_str())
}

/// A reply being written now.
#[derive(Debug, Default)]
pub(crate) struct LiveReply {
    pub stop: ReplyStop,
}

/// `(project, reply id)` → the reply. The reply id is the turn's `orc.chat` command id, or an id
/// of its own when the caller gave none.
pub(crate) type LiveReplies = Mutex<HashMap<(String, String), Arc<LiveReply>>>;

/// Keeps a reply in [`LiveReplies`] while it runs.
pub(crate) struct LiveGuard<'a> {
    replies: &'a LiveReplies,
    key: (String, String),
    pub reply: Arc<LiveReply>,
}

impl<'a> LiveGuard<'a> {
    pub fn new(replies: &'a LiveReplies, project: &str, reply_id: &str) -> Self {
        let key = (project.to_owned(), reply_id.to_owned());
        let reply = Arc::new(LiveReply::default());
        // A repeated send of a message whose reply still runs is refused later: the running
        // one keeps its place.
        lock(replies)
            .entry(key.clone())
            .or_insert_with(|| reply.clone());
        Self {
            replies,
            key,
            reply,
        }
    }

    pub fn reply_id(&self) -> &str {
        &self.key.1
    }
}

impl Drop for LiveGuard<'_> {
    fn drop(&mut self) {
        let mut replies = lock(self.replies);
        if replies
            .get(&self.key)
            .is_some_and(|r| Arc::ptr_eq(r, &self.reply))
        {
            replies.remove(&self.key);
        }
    }
}

/// `orc.stop` params: the reply, one run, or every run of the project. None of them is what a
/// typed stop word says: the reply being written, else the one active run.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StopParams {
    project_id: String,
    #[serde(default)]
    reply_id: Option<String>,
    #[serde(default)]
    workflow_id: Option<String>,
    #[serde(default)]
    all_runs: bool,
}

/// A stop word the person typed, shown in the chat as typed.
struct Typed<'a> {
    text: &'a str,
    principal: &'a str,
    person: bool,
    command_id: Option<&'a str>,
}

/// What the durable record says about a reply's end.
enum Recorded {
    /// This call recorded the stop.
    Now,
    /// It was recorded before.
    Before,
    /// The reply ended by itself first.
    Finished,
}

/// The person's message got its answer, in the transaction that writes it. `false`: it was
/// stopped, and nothing more is written for it.
pub(crate) fn finish_message(tx: &Connection, message_id: &str) -> Result<bool> {
    Ok(tx.execute(
        "UPDATE orc_messages SET state = 'handled' WHERE message_id = ?1 AND state <> 'stopped'",
        [message_id],
    )? == 1)
}

/// Whether the person stopped the reply to `message_id`.
pub(crate) fn message_stopped(conn: &Connection, message_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM orc_messages WHERE message_id = ?1 AND state = 'stopped')",
        [message_id],
        |r| r.get(0),
    )?)
}

/// What `orc.chat` returns for a stopped message.
pub(crate) fn stopped_response(message_id: &str) -> Value {
    json!({"message_id": message_id, "reply": "", "stopped": true, "replayed": false})
}

/// The project's work still going: its active runs, and a requirements run with no run of its
/// own yet. A status check is part of the reply that started it, not a run of the person's.
fn active_runs(conn: &Connection, project: &str) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT workflow_id, issue_id, params FROM workflows
         WHERE project_id = ?1 AND status IN ('running', 'waiting') AND definition_id <> ?2
         ORDER BY created_at, workflow_id",
    )?;
    let mut runs = stmt
        .query_map([project, crate::status_answer::DEFINITION_ID], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(id, issue, params)| {
            let params: Value = serde_json::from_str(&params).unwrap_or_default();
            let what = ["title", "brief"]
                .iter()
                .filter_map(|k| params[k].as_str())
                .find_map(|s| s.lines().map(str::trim).find(|l| !l.is_empty()));
            let what = what.map(|w| tamma_core::redact::sanitize(w, TITLE_CHARS));
            let title = match what {
                Some(what) => format!("{issue}: {what}"),
                None => issue,
            };
            json!({"workflow_id": id, "title": title})
        })
        .collect::<Vec<_>>();
    for row in crate::requirements::store::list(conn, Some(project), None, true, 50)? {
        let listed = row
            .work_workflow_id
            .as_deref()
            .is_some_and(|work| runs.iter().any(|r| r["workflow_id"] == work));
        if !listed {
            runs.push(json!({"workflow_id": row.run_id, "title": "Gathering requirements"}));
        }
    }
    Ok(runs)
}

fn titles(runs: &[Value]) -> String {
    runs.iter()
        .filter_map(|r| r["title"].as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

/// The notice of a stop, in the chat. Desktop says it in the window's language from `stop`.
fn notice(
    tx: &Connection,
    project: &str,
    orc_id: &str,
    outcome: &str,
    runs: &[Value],
    causation_id: Option<&str>,
    now: &str,
) -> Result<()> {
    let text = match outcome {
        "reply_stopped" if runs.is_empty() => "Stopped this reply.".to_owned(),
        "reply_stopped" => format!("Stopped this reply. Still running: {}.", titles(runs)),
        "run_stopped" => format!(
            "Stopped: {}. A stopped run can't be resumed; start the work again to go on.",
            titles(runs)
        ),
        "choose_run" => format!("Which run should Tamma stop? {}.", titles(runs)),
        _ => "Nothing is running in this project.".to_owned(),
    };
    let stop = json!({"outcome": outcome, "runs": runs});
    let id = record_message(
        tx,
        &OrcMessage {
            channel: "chat",
            direction: "outbound",
            project_id: project,
            // Not `orc`: a notice answers nothing, and a waiting message was not written
            // "before Tamma's latest words" because of it.
            kind: "stop",
            body: json!({"text": text, "stop": stop}),
            correlation_id: None,
            causation_id,
        },
        now,
    )?;
    ev(
        "ORC.MESSAGE.APPENDED",
        json!({"projectId": project, "text": text, "author": "orc", "failure": Value::Null,
               "messageId": id, "inReplyTo": causation_id, "stop": stop}),
    )
    .tag("projectId", project)
    .tag("orcId", orc_id)
    .emit(tx)
}

/// One message of the person's in the chat that no turn reads.
fn record_unread(
    tx: &Connection,
    project: &str,
    orc_id: &str,
    typed: &Typed<'_>,
    state: &str,
    now: &str,
) -> Result<String> {
    let id = record_message(
        tx,
        &OrcMessage {
            channel: "chat",
            direction: "inbound",
            project_id: project,
            kind: "user",
            body: json!({"text": typed.text, "author": typed.principal, "person": typed.person}),
            correlation_id: typed.command_id,
            causation_id: None,
        },
        now,
    )?;
    tx.execute(
        "UPDATE orc_messages SET state = ?2 WHERE message_id = ?1",
        params![id, state],
    )?;
    // It answers no question Tamma asked, so an open one stays open.
    ev(
        "ORC.MESSAGE.SUBMITTED",
        json!({"projectId": project, "text": submitted_message_text(typed.text), "author": "user",
               "messageId": id, "commandId": typed.command_id, "beforeQuestion": true}),
    )
    .tag("projectId", project)
    .tag("orcId", orc_id)
    .emit(tx)?;
    Ok(id)
}

/// Records that the reply `reply_id` was stopped, with its notice, unless it ended first. The
/// message leaves the queue with it: it is neither read again nor shown as cut off.
fn record_reply_stop(
    tx: &Connection,
    project: &str,
    reply_id: &str,
    live: bool,
    now: &str,
) -> Result<(Recorded, Option<String>)> {
    let message: Option<(String, String)> = tx
        .query_row(
            "SELECT message_id, state FROM orc_messages
             WHERE project_id = ?1 AND channel = 'chat' AND kind = 'user'
               AND (correlation_id = ?2 OR message_id = ?2)",
            [project, reply_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let queued: Option<(String, String, Option<String>, String, bool)> = tx
        .query_row(
            "SELECT queue_id, text, attachments, author, person FROM chat_queue
             WHERE project_id = ?1 AND turn_id = ?2 AND state = 'picked'",
            [project, reply_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let orc_id = ensure_orc(tx, project, now)?;
    let message_id = match (message, &queued) {
        (Some((id, state)), _) if state == "stopped" => return Ok((Recorded::Before, Some(id))),
        (Some((id, state)), _) if state == "handled" || !(live || queued.is_some()) => {
            return Ok((Recorded::Finished, Some(id)))
        }
        (Some((id, _)), _) => {
            tx.execute(
                "UPDATE orc_messages SET state = 'stopped' WHERE message_id = ?1",
                [&id],
            )?;
            id
        }
        // Picked up, but its turn has not put it in the chat yet. Recorded here, the turn then
        // finds it there and begins nothing.
        (None, Some((_, text, attachments, author, person))) => {
            let names = super::queue::attachment_names(attachments.as_deref()).join(", ");
            let typed = Typed {
                text: if text.is_empty() { &names } else { text },
                principal: author,
                person: *person,
                command_id: Some(reply_id),
            };
            record_unread(tx, project, &orc_id, &typed, "stopped", now)?
        }
        (None, None) => return Ok((Recorded::Finished, None)),
    };
    if let Some((queue_id, ..)) = &queued {
        tx.execute(
            "UPDATE chat_queue SET state = 'stopped', text = '', attachments = NULL, updated_at = ?2
             WHERE queue_id = ?1 AND state = 'picked'",
            [queue_id.as_str(), now],
        )?;
        queue_changed(tx, project, queue_id, "stopped")?;
    }
    let runs = active_runs(tx, project)?;
    notice(
        tx,
        project,
        &orc_id,
        "reply_stopped",
        &runs,
        Some(&message_id),
        now,
    )?;
    Ok((Recorded::Now, Some(message_id)))
}

impl Workflows {
    /// `orc.stop {project_id, reply_id?, workflow_id?, all_runs?}`: ends the reply being written
    /// or a run, at once and without the model. Returns `outcome` (`reply_stopped`,
    /// `run_stopped`, `already_finished`, `choose_run` or `nothing_running`) and `runs`: those
    /// stopped, or those still going. A run stopped here is cancelled (`workflow.cancel`).
    pub fn orc_stop(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: StopParams = crate::docs::parse(raw)?;
        let project = p.project_id.as_str();
        stable_id("project_id", project)?;
        if let Some(reply_id) = &p.reply_id {
            let stopped = self.stop_reply(project, reply_id)?;
            let outcome = if stopped {
                "reply_stopped"
            } else {
                "already_finished"
            };
            let runs = self.read(|c| active_runs(c, project))?;
            return Ok(json!({"project_id": project, "outcome": outcome, "runs": runs}));
        }
        if p.workflow_id.is_none() && !p.all_runs {
            return self.stop_what_runs(project, principal, None);
        }
        let mut runs = self.read(|c| active_runs(c, project))?;
        if let Some(id) = &p.workflow_id {
            runs.retain(|r| r["workflow_id"] == id.as_str());
            if runs.is_empty() && !self.read(|c| run_of(c, project, id))? {
                return Err(WorkflowError::not_found(
                    "No run with that id in this project.",
                ));
            }
        }
        let runs = self.stop_runs(runs, principal)?;
        if runs.is_empty() {
            return Ok(json!({"project_id": project, "outcome": "already_finished", "runs": []}));
        }
        self.say_stopped(project, "run_stopped", &runs, None)?;
        Ok(json!({"project_id": project, "outcome": "run_stopped", "runs": runs}))
    }

    /// A message that is only a stop word, typed in the chat: acts at once and starts no turn.
    /// Sent again with the same command id, it stops nothing more.
    pub(crate) fn typed_stop(
        &self,
        project: &str,
        text: &str,
        principal: &str,
        person: bool,
        command_id: Option<&str>,
    ) -> Result<Value> {
        if let Some(cid) = command_id {
            let seen: bool = self.read(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orc_messages
                     WHERE correlation_id = ?1 AND channel = 'chat' AND kind = 'user')",
                    [cid],
                    |r| r.get(0),
                )?)
            })?;
            if seen {
                return Ok(json!({"project_id": project, "state": "stop", "replayed": true}));
            }
        }
        let typed = Typed {
            text,
            principal,
            person,
            command_id,
        };
        let stop = self.stop_what_runs(project, principal, Some(&typed))?;
        Ok(json!({"project_id": project, "state": "stop", "stop": stop, "replayed": false}))
    }

    /// The replies being written; with none, the one active run; with several, asks which.
    fn stop_what_runs(
        &self,
        project: &str,
        principal: &str,
        typed: Option<&Typed<'_>>,
    ) -> Result<Value> {
        let mut replies: Vec<String> = lock(&self.live_replies)
            .keys()
            .filter(|(p, _)| p == project)
            .map(|(_, id)| id.clone())
            .collect();
        let picked: Option<String> = self.read(|c| {
            Ok(c.query_row(
                "SELECT turn_id FROM chat_queue WHERE project_id = ?1 AND state = 'picked'",
                [project],
                |r| r.get(0),
            )
            .optional()?)
        })?;
        replies.extend(picked);
        replies.sort();
        replies.dedup();
        let mut stopped = false;
        for reply_id in &replies {
            stopped |= self.stop_reply(project, reply_id)?;
        }
        let runs = self.read(|c| active_runs(c, project))?;
        // A reply's own notice says it stopped; what was typed still shows.
        let (outcome, runs) = if stopped {
            ("reply_stopped", runs)
        } else {
            match runs.len() {
                0 => ("nothing_running", runs),
                1 => match self.stop_runs(runs, principal)? {
                    stopped if stopped.is_empty() => ("nothing_running", stopped),
                    stopped => ("run_stopped", stopped),
                },
                _ => ("choose_run", runs),
            }
        };
        self.tx(|tx| {
            let now = self.now();
            let orc_id = ensure_orc(tx, project, &now)?;
            let typed = typed
                .map(|t| record_unread(tx, project, &orc_id, t, "handled", &now))
                .transpose()?;
            if outcome != "reply_stopped" {
                notice(tx, project, &orc_id, outcome, &runs, typed.as_deref(), &now)?;
            }
            Ok(())
        })?;
        Ok(json!({"project_id": project, "outcome": outcome, "runs": runs}))
    }

    /// Stops one reply. `false`: it had ended, or was stopped, before this call.
    fn stop_reply(&self, project: &str, reply_id: &str) -> Result<bool> {
        let live = lock(&self.live_replies)
            .get(&(project.to_owned(), reply_id.to_owned()))
            .cloned();
        let first = live.as_ref().is_some_and(|r| r.stop.stop());
        self.cfg.faults.hit("orc.stop.before_record")?;
        let (recorded, message_id) =
            self.tx(|tx| record_reply_stop(tx, project, reply_id, live.is_some(), &self.now()))?;
        let stopped = match recorded {
            Recorded::Now => true,
            // The turn saw the flag this call set, and recorded it first.
            Recorded::Before => first,
            Recorded::Finished => false,
        };
        if let Some(message_id) = message_id.filter(|_| stopped) {
            self.stop_status_check(&message_id, "person");
        }
        Ok(stopped)
    }

    /// The turn saw that it was stopped: makes sure that is recorded, and answers so.
    pub(crate) fn reply_was_stopped(
        &self,
        project: &str,
        reply_id: &str,
        message_id: &str,
    ) -> Result<Value> {
        self.tx(|tx| record_reply_stop(tx, project, reply_id, true, &self.now()))?;
        Ok(stopped_response(message_id))
    }

    /// Cancels the status check a stopped reply runs, when it runs one.
    pub(crate) fn stop_status_check(&self, message_id: &str, principal: &str) {
        let run: Result<Option<String>> = self.read(|c| {
            Ok(c.query_row(
                "SELECT workflow_id FROM workflows
                 WHERE issue_id = ?1 AND definition_id = ?2 AND status IN ('running', 'waiting')",
                params![
                    format!("status-{message_id}"),
                    crate::status_answer::DEFINITION_ID
                ],
                |r| r.get(0),
            )
            .optional()?)
        });
        let cancelled = run.and_then(|run| match run {
            Some(id) => self
                .workflow_cancel(json!({"workflow_id": id}), principal)
                .map(drop),
            None => Ok(()),
        });
        if let Err(e) = cancelled {
            tracing::warn!(error = %e, "a stopped reply's status check was not cancelled");
        }
    }

    /// Cancels `runs` and returns those this call ended; one that ended meanwhile is left out.
    fn stop_runs(&self, runs: Vec<Value>, principal: &str) -> Result<Vec<Value>> {
        let mut stopped = Vec::new();
        let mut failed = None;
        for run in runs {
            let id = run["workflow_id"].as_str().unwrap_or_default().to_owned();
            let cancelled = if id.starts_with(crate::requirements::driver::RUN_PREFIX) {
                self.requirements_cancel(json!({"run_id": id}), principal)
            } else {
                self.workflow_cancel(json!({"workflow_id": id}), principal)
            };
            match cancelled {
                Ok(_) => stopped.push(run),
                Err(e) if e.stable_code() == Some("WORKFLOW.STATE.TERMINAL") => {}
                Err(e) => {
                    // Cancelled here, but a run on another machine could not be told.
                    let ended = self.read(|c| {
                        Ok(crate::engine::load_workflow(c, &id)?.status == "cancelled")
                    })?;
                    if ended {
                        tracing::warn!(workflow_id = id, error = %e, "a stopped run's cleanup failed");
                        stopped.push(run);
                    } else {
                        failed = Some(e);
                    }
                }
            }
        }
        match failed {
            Some(e) if stopped.is_empty() => Err(e),
            _ => Ok(stopped),
        }
    }

    fn say_stopped(
        &self,
        project: &str,
        outcome: &str,
        runs: &[Value],
        causation_id: Option<&str>,
    ) -> Result<()> {
        self.tx(|tx| {
            let now = self.now();
            let orc_id = ensure_orc(tx, project, &now)?;
            notice(tx, project, &orc_id, outcome, runs, causation_id, &now)
        })
    }

    /// Registers a reply as being written until the guard drops.
    pub(crate) fn live_reply(&self, project: &str, command_id: Option<&str>) -> LiveGuard<'_> {
        let id = command_id.map_or_else(new_id, str::to_owned);
        LiveGuard::new(&self.live_replies, project, &id)
    }
}

/// Whether `id` names a run of `project`, whatever its state.
fn run_of(conn: &Connection, project: &str, id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM workflows WHERE workflow_id = ?1 AND project_id = ?2)
             OR EXISTS(SELECT 1 FROM requirements_runs WHERE run_id = ?1 AND project_id = ?2)",
        [id, project],
        |r| r.get(0),
    )?)
}
