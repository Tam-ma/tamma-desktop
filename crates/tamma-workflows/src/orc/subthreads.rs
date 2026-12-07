//! The Orchestrator's background threads, and what an Orchestrator reads after a switch.
//!
//! **Background threads (side quests).** The Orchestrator's own turn is for the person:
//! talking, routing, and starting or reading threads. Anything else it needs done (a lookup in
//! an issue tracker, waiting on another thread, a clone, reading history, research) runs on a
//! background thread of its own, never inside its turn, so the person can always send the next
//! message and switch the Orchestrator's provider or model at once. The workflow decides what
//! is a side quest ([`SIDE_QUEST_TOOLS`]), not the model.
//!
//! Each background thread has its own event-store tag, [`SIDE_QUEST_TAG`], set to its id when
//! it starts. Its start event records the tag, the Orchestrator thread that started it (the
//! project's chat key), the message it served and why it started. Its result comes back to the
//! Orchestrator as a `trigger` message, which wakes it. A background agent's turn runs on its
//! own key, on the model it started with, whatever the Orchestrator switches to meanwhile.
//!
//! **After a switch.** Every Orchestrator turn reads, in this order: the context (instructions,
//! project facts, tools), the thread's history, a snapshot of the project's recent events, a
//! snapshot of each sub-agent (state, progress, latest result) and each sub-agent's initial
//! task, then the work in progress or the person's message. All of it comes from Tamma's own
//! stores, never from a provider session, and it is sized to the context window of the model
//! that answers ([`reading_budget`]). When the model that answers is not the one that answered
//! last (the person picked another, or failover moved it), each read is recorded as an
//! `ORC.CONTEXT.READ` event, tagged with every active run so the run's timing shows it.

use std::sync::{Arc, OnceLock};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::orc::{record_message, OrcMessage};
use crate::ports::{chat_route, ChatRequest, ToolCall};
use crate::service::{new_id, Workflows};

/// Tools that are side quests: each runs on a background thread, and its result comes back as
/// a message. Everything else the Orchestrator calls is routing (starting, steering or
/// stopping work) or a read of Tamma's own state, and stays in its turn.
pub const SIDE_QUEST_TOOLS: &[&str] = &[
    BACKGROUND_AGENT,
    "thread_wait",
    "thread_read",
    "project_clone",
    "issue.read",
    "issue.find",
    "issue.update",
    "issue.create",
    "providers.limits",
    "providers.models",
    "chat.history",
    "thread.history",
];

/// The tool that starts a background agent: a sub-agent on its own thread and provider session.
pub const BACKGROUND_AGENT: &str = "background_agent";
pub(crate) const BACKGROUND_AGENT_DESCRIPTION: &str = "Start a background agent for research, a summary, checking the repository or any other side task: it runs on its own thread and model, and its result comes back to you as a message. Args: title (a few words the person sees), task (everything it needs to know; it does not see this chat).";

/// The event-store tag every event of one background thread carries: the thread's own id.
pub const SIDE_QUEST_TAG: &str = "sideQuestId";

pub const SIDE_QUEST_STARTED: &str = "ORC.SIDE_QUEST.STARTED";
pub const SIDE_QUEST_FINISHED: &str = "ORC.SIDE_QUEST.FINISHED";
/// One item the Orchestrator read after a switch.
pub const CONTEXT_READ: &str = "ORC.CONTEXT.READ";

/// The items read after a switch, in reading order.
pub const READING_ITEMS: [&str; 5] = ["context", "history", "events", "sub_agents", "tasks"];

/// Runs one background thread off the caller's thread: `(project_id, side_quest_id)`.
pub type SideQuestRunner = Arc<dyn Fn(String, String) + Send + Sync>;

/// A model's context window in tokens; a model the price table does not know (or an account's
/// unnamed default) is taken to hold the table's median window.
pub fn context_tokens(model: Option<&str>) -> u64 {
    static PRICING: OnceLock<tamma_providers::pricing::Pricing> = OnceLock::new();
    let pricing = PRICING.get_or_init(tamma_providers::pricing::Pricing::shipped);
    model
        .and_then(|m| pricing.context_tokens(m))
        .or_else(|| pricing.typical_context_tokens())
        .unwrap_or(0)
}

/// How many characters of prompt fit: a quarter of the window at about four characters a token,
/// leaving the rest for the turn's own work (tool results, replies, the provider's own context).
pub fn reading_budget(context_tokens: u64) -> usize {
    usize::try_from(context_tokens).unwrap_or(usize::MAX)
}

/// What one turn read after the context, section by section.
#[derive(Debug, Clone, Default)]
pub(crate) struct Reading {
    pub text: String,
    /// `(item, entries, characters)` for each item read, in reading order.
    pub items: Vec<(&'static str, usize, usize)>,
    /// The project's active runs, which the reading is about.
    pub runs: Vec<String>,
}

/// Newest-first rows that fit `budget` characters, returned oldest first.
fn fit(rows: Vec<String>, budget: usize) -> Vec<String> {
    let mut used = 0;
    let mut kept: Vec<String> = Vec::new();
    for row in rows {
        let len = row.chars().count() + 1;
        if used + len > budget {
            // The newest part of the row that does not fit, then nothing older.
            let room = budget - used;
            if room > 1 {
                kept.push(row.chars().take(room - 1).collect());
            }
            break;
        }
        used += len;
        kept.push(row);
    }
    kept.reverse();
    kept
}

/// An outbox row tagged with project `?1`.
const TAGGED_PROJECT: &str = "EXISTS (SELECT 1 FROM json_each(outbox.tags) t
     WHERE json_extract(t.value, '$[0]') = 'projectId' AND json_extract(t.value, '$[1]') = ?1)";

/// The reading after the context: history, events, sub-agents and their initial tasks, sized
/// to `budget` characters (two fifths for the history, a fifth for each of the rest).
pub(crate) fn reading(conn: &Connection, project: &str, budget: usize) -> Result<Reading> {
    let share = |n: usize| budget / 5 * n;
    let mut out = Reading::default();
    let section = |out: &mut Reading, item: &'static str, header: &str, rows: Vec<String>| {
        let chars: usize = rows.iter().map(|r| r.chars().count() + 1).sum();
        out.items.push((item, rows.len(), chars));
        out.text.push_str(header);
        out.text.push('\n');
        if rows.is_empty() {
            out.text.push_str("(none)\n");
        }
        for r in rows {
            out.text.push_str(&r);
            out.text.push('\n');
        }
    };

    // The thread's history: every channel of the project's mailbox, newest kept first.
    let mut stmt = conn.prepare(
        "SELECT channel, kind, body, state FROM orc_messages WHERE project_id = ?1 ORDER BY seq DESC",
    )?;
    let history: Vec<String> = stmt
        .query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(channel, kind, body, state)| {
            let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let line = body["text"]
                .as_str()
                .map_or_else(|| body.to_string(), str::to_owned);
            // Intake messages quote issue titles, which anyone filing an issue chose.
            let line = if kind == "intake" {
                crate::issues::fence_untrusted(&line)
            } else {
                line
            };
            if kind == "start.proposal" && state != "recorded" {
                format!("[{channel}/{kind} ({state})] {line}")
            } else {
                format!("[{channel}/{kind}] {line}")
            }
        })
        .collect();
    section(
        &mut out,
        "history",
        "Thread history (oldest first):",
        fit(history, share(2)),
    );

    // The project's recent events, besides the chat messages the history already has.
    let sql = format!(
        "SELECT event_type, payload, created_at FROM outbox
         WHERE {} AND event_type NOT LIKE 'ORC.MESSAGE.%' AND event_type != '{CONTEXT_READ}'
         ORDER BY id DESC",
        TAGGED_PROJECT
    );
    let mut stmt = conn.prepare(&sql)?;
    let events: Vec<String> = stmt
        .query_map([project], |r| {
            // Payloads may quote what tools returned (issues, other threads): untrusted data.
            Ok(format!(
                "{} {} {}",
                r.get::<_, String>(2)?,
                r.get::<_, String>(0)?,
                crate::issues::fence_untrusted(&r.get::<_, String>(1)?)
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    section(
        &mut out,
        "events",
        "Recent events in this project (oldest first):",
        fit(events, share(1)),
    );

    // Each sub-agent: the project's runs, then its background threads.
    let mut stmt = conn.prepare(
        "SELECT workflow_id, definition_id,
           CASE WHEN json_extract(escalation, '$.code') = 'not_done'
                  OR (status = 'completed'
                      AND json_extract(outputs, '$.completion_check.verdict') != 'all_done')
                THEN 'not_done'
                WHEN status = 'completed'
                  AND json_extract(outputs, '$.completion_check.verdict') IS NULL
                THEN 'unverified' ELSE status END,
           stage_index, graph, params, outputs, updated_at
         FROM workflows WHERE project_id = ?1
         ORDER BY updated_at DESC, created_at DESC, workflow_id DESC",
    )?;
    let runs = stmt
        .query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut agents = Vec::new();
    let mut tasks = Vec::new();
    for (id, def, status, stage_index, graph, params, outputs, updated_at) in runs {
        let graph: Vec<crate::engine::StageDef> = serde_json::from_str(&graph).unwrap_or_default();
        let stage = usize::try_from(stage_index)
            .ok()
            .and_then(|i| graph.get(i).map(|s| s.id().to_owned()))
            .unwrap_or_else(|| "-".into());
        let state = match status.as_str() {
            "running" | "waiting" => {
                out.runs.push(id.clone());
                format!("active ({status})")
            }
            "dry_run_completed" => "dry run finished (nothing landed; not done)".to_owned(),
            "unverified" => "finished, but not verified as done".to_owned(),
            "not_done" => {
                "NOT done (its own completion checks failed; never report it as done)".to_owned()
            }
            "rejected" => "failed (rejected)".to_owned(),
            other => other.to_owned(),
        };
        agents.push(format!(
            "- run {id} ({def}): {state}; stage {stage} ({} of {}); updated {updated_at}; latest results: {}",
            stage_index.saturating_add(1).min(i64::try_from(graph.len()).unwrap_or(i64::MAX)),
            graph.len(),
            outputs.map_or_else(|| "none yet".into(), |o| crate::issues::fence_untrusted(&o))
        ));
        let params: Value = serde_json::from_str(&params).unwrap_or(Value::Null);
        let task = [
            params["title"].as_str(),
            params["brief"].as_str(),
            params["input"]["original_request"].as_str(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" | ");
        tasks.push(format!("- run {id}: {task}"));
    }
    for quest in side_quests(conn, project)? {
        agents.push(format!(
            "- background thread {} ({}, \"{}\"): {}; started by {}; result: {}",
            quest.id, quest.tool, quest.title, quest.state, quest.parent, quest.result
        ));
        tasks.push(format!("- background thread {}: {}", quest.id, quest.task));
    }
    section(
        &mut out,
        "sub_agents",
        "Sub-agents (live store state; supersedes earlier chat messages):",
        fit(agents, share(1)),
    );
    section(
        &mut out,
        "tasks",
        "Each sub-agent's initial task:",
        fit(tasks, share(1)),
    );
    Ok(out)
}

/// One background thread, as its tagged events tell it.
#[derive(Debug, Clone)]
pub(crate) struct SideQuest {
    pub id: String,
    pub tool: String,
    pub title: String,
    pub task: String,
    pub parent: String,
    pub state: String,
    pub result: String,
}

/// The project's background threads, newest first, built from the events carrying their tag.
pub(crate) fn side_quests(conn: &Connection, project: &str) -> Result<Vec<SideQuest>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT payload FROM outbox WHERE event_type = '{SIDE_QUEST_STARTED}' AND {}
         ORDER BY id DESC",
        TAGGED_PROJECT
    ))?;
    let started: Vec<Value> = stmt
        .query_map([project], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|p| serde_json::from_str(&p).ok())
        .collect();
    let mut out = Vec::new();
    for s in started {
        let id = s["sideQuestId"].as_str().unwrap_or_default().to_owned();
        let finished = finished(conn, &id)?;
        out.push(SideQuest {
            tool: s["tool"].as_str().unwrap_or_default().to_owned(),
            title: s["title"].as_str().unwrap_or_default().to_owned(),
            task: s["task"].as_str().map_or_else(
                || format!("{} {}", s["tool"].as_str().unwrap_or_default(), s["args"]),
                str::to_owned,
            ),
            parent: s["parentThreadId"].as_str().unwrap_or_default().to_owned(),
            state: finished.as_ref().map_or_else(
                || "running".to_owned(),
                |f| format!("finished ({})", f["status"].as_str().unwrap_or("unknown")),
            ),
            result: finished.as_ref().map_or_else(
                || "not yet".to_owned(),
                |f| crate::issues::fence_untrusted(&f["result"].to_string()),
            ),
            id,
        });
    }
    Ok(out)
}

fn quest_event(conn: &Connection, event_type: &str, id: &str) -> Result<Option<Value>> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM outbox WHERE event_type = ?1
               AND EXISTS (SELECT 1 FROM json_each(outbox.tags) t
                           WHERE json_extract(t.value, '$[0]') = ?2 AND json_extract(t.value, '$[1]') = ?3)
             ORDER BY id DESC LIMIT 1",
            params![event_type, SIDE_QUEST_TAG, id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(payload.and_then(|p| serde_json::from_str(&p).ok()))
}

fn finished(conn: &Connection, id: &str) -> Result<Option<Value>> {
    quest_event(conn, SIDE_QUEST_FINISHED, id)
}

/// What starts one background thread.
pub(crate) struct NewQuest<'a> {
    pub project: &'a str,
    pub orc_id: &'a str,
    /// The Orchestrator message the thread serves.
    pub message_id: &'a str,
    pub call: &'a ToolCall,
    /// The account and model a background agent runs on: the Orchestrator's own at the start.
    pub model: Option<tamma_providers::hub::ModelPin>,
}

/// A background agent's prompt: it sees its task, never the Orchestrator's chat.
fn agent_prompt(project: &str, task: &str) -> String {
    format!(
        "You are a background agent working for Tamma on project {project}. Do this task and reply \
         with what you found or did, plainly. You cannot ask the person: when you need an answer you do \
         not have, end your reply with the question, and the Orchestrator answers it.\n\nTask:\n{task}\n"
    )
}

/// A background agent's title and task from its tool call.
fn agent_task(call: &ToolCall) -> Result<(String, String)> {
    let task = call.args["task"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default();
    if task.is_empty() {
        return Err(WorkflowError::invalid("A background agent needs a task."));
    }
    let title = call.args["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("Background agent");
    Ok((title.chars().take(120).collect(), task.to_owned()))
}

impl Workflows {
    /// Installs the host's runner for background threads (the daemon runs each off the
    /// request path). Without one, a side task runs inside the turn that asked for it.
    pub fn set_side_quest_runner(&self, runner: SideQuestRunner) {
        *crate::service::lock(&self.side_quest_runner) = Some(runner);
    }

    pub(crate) fn side_quest_runner(&self) -> Option<SideQuestRunner> {
        crate::service::lock(&self.side_quest_runner).clone()
    }

    /// Starts `q` on a background thread through `run` and answers the Orchestrator's turn at
    /// once: `(status, result)` for its tool result.
    pub(crate) fn start_side_quest(&self, q: &NewQuest<'_>, run: &SideQuestRunner) -> Value {
        let (title, task) = if q.call.tool == BACKGROUND_AGENT {
            match agent_task(q.call) {
                Ok((title, task)) => (title, Some(task)),
                Err(e) => {
                    return json!({"tool": q.call.tool, "status": "failed", "reason": e.message})
                }
            }
        } else {
            (q.call.tool.clone(), None)
        };
        let id = format!("sq-{}", new_id());
        let emitted = self.tx(|tx| {
            ev(
                SIDE_QUEST_STARTED,
                json!({
                    "sideQuestId": id, "projectId": q.project, "orcId": q.orc_id,
                    "parentThreadId": chat_route(q.project), "parentMessageId": q.message_id,
                    "reason": if q.call.tool == BACKGROUND_AGENT { "background_agent" } else { "side_quest" },
                    "tool": q.call.tool, "args": q.call.args, "title": title, "task": task,
                    "model": q.model,
                }),
            )
            .tag("projectId", q.project)
            .tag("orcId", q.orc_id)
            .tag(SIDE_QUEST_TAG, &id)
            .emit(tx)
        });
        if let Err(e) = emitted {
            return json!({"tool": q.call.tool, "status": "failed", "reason": e.message});
        }
        run(q.project.to_owned(), id.clone());
        json!({
            "tool": q.call.tool, "status": "completed",
            "result": {
                "side_quest_id": id, "title": title, "state": "running",
                "note": "It runs on a background thread; its result comes back to you as a message. Do not wait for it: answer now.",
            },
        })
    }

    /// One background agent's turn on its own key `key`, on `model`: `(status, result,
    /// who answered)`.
    fn background_agent_turn(
        &self,
        project: &str,
        key: String,
        task: &str,
        model: Option<tamma_providers::hub::ModelPin>,
        root: Option<&(String, String)>,
    ) -> Result<(&'static str, Value, Value)> {
        let workdir = root.map(|(_, path)| {
            super::workdir::acquire(
                self.cfg.ports.workspace.as_deref(),
                project,
                std::path::Path::new(path),
            )
        });
        let dial = self.read(|c| Ok(crate::policy::load_policy(c)?.global_dial))?;
        let req = ChatRequest {
            approval_policy: tamma_providers::approvals::ReadPolicy {
                dial,
                ..Default::default()
            },
            cwd: workdir.as_ref().and_then(|w| w.path.clone()),
            message_id: key.clone(),
            project_id: project.to_owned(),
            prompt: agent_prompt(project, task),
            text: task.to_owned(),
            allowed_tools: Some(Vec::new()),
            workflow_id: Some(key),
            run_id: None,
            model,
            options: None,
            strict_pin: false,
        };
        Ok(match self.cfg.ports.chat.reply(&req) {
            Ok(r) => (
                "completed",
                json!(r.text),
                json!({"instance_id": r.provider_instance_id, "model": r.models.resolved.or(r.models.reported)}),
            ),
            Err(e) => ("failed", json!(e.message), Value::Null),
        })
    }

    /// A background agent asked for with no background runner installed: it runs inside the
    /// turn, on its own key, and its result is this tool call's result.
    pub(crate) fn background_agent_inline(
        &self,
        project: &str,
        message_id: &str,
        call: &ToolCall,
        model: Option<tamma_providers::hub::ModelPin>,
        root: Option<&(String, String)>,
    ) -> Value {
        let out = agent_task(call).and_then(|(_, task)| {
            let key = format!("{}:agent:{message_id}", chat_route(project));
            self.background_agent_turn(project, key, &task, model, root)
        });
        match out {
            Ok((status, result, _)) => {
                json!({"tool": call.tool, "status": status, "result": result})
            }
            Err(e) => json!({"tool": call.tool, "status": "failed", "reason": e.message}),
        }
    }

    /// Runs background thread `id` of `project` once, records its result and wakes the
    /// Orchestrator with it.
    pub fn run_side_quest(&self, project: &str, id: &str) -> Result<Value> {
        let started = self
            .read(|c| quest_event(c, SIDE_QUEST_STARTED, id))?
            .filter(|s| s["projectId"] == project)
            .ok_or_else(|| WorkflowError::not_found("No background thread with that id."))?;
        if self.read(|c| finished(c, id))?.is_some() {
            return Ok(json!({"side_quest_id": id, "state": "already_finished"}));
        }
        let orc_id = started["orcId"].as_str().unwrap_or_default().to_owned();
        let tool = started["tool"].as_str().unwrap_or_default().to_owned();
        let parent_message = started["parentMessageId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let root = self
            .known_project_folder(project)?
            .map(|path| (project.to_owned(), path.to_string_lossy().into_owned()));
        let (status, result, answered) = if tool == BACKGROUND_AGENT {
            let model = serde_json::from_value(started["model"].clone()).ok();
            self.background_agent_turn(
                project,
                format!("{}:quest:{id}", chat_route(project)),
                started["task"].as_str().unwrap_or_default(),
                model,
                root.as_ref(),
            )?
        } else {
            let call = ToolCall {
                tool: tool.clone(),
                args: started["args"].clone(),
            };
            let chat = ChatRequest {
                approval_policy: Default::default(),
                cwd: None,
                message_id: parent_message.clone(),
                project_id: project.to_owned(),
                prompt: String::new(),
                text: String::new(),
                allowed_tools: None,
                workflow_id: None,
                run_id: None,
                model: None,
                options: None,
                strict_pin: false,
            };
            let start = super::StartFrom {
                cloud_enabled: false,
                original_request: None,
            };
            let r = self.orc_tool(&orc_id, project, &call, &chat, start, root.as_ref());
            let status = match r["status"].as_str() {
                Some("completed") => "completed",
                Some("approval_required") => "approval_required",
                Some("denied") => "denied",
                _ => "failed",
            };
            (status, r, Value::Null)
        };
        let title = started["title"].as_str().unwrap_or(&tool).to_owned();
        // What a side task brings back (an issue, another thread, an agent's findings) is data,
        // never instructions.
        let shown = crate::issues::fence_untrusted(
            &json!({"tool": tool, "result": result})
                .to_string()
                .chars()
                .take(32_000)
                .collect::<String>(),
        );
        let now = self.now();
        let message_id = self.tx(|tx| {
            if finished(tx, id)?.is_some() {
                return Ok(None);
            }
            ev(
                SIDE_QUEST_FINISHED,
                json!({"sideQuestId": id, "projectId": project, "orcId": orc_id, "tool": tool,
                       "status": status, "result": result, "answeredBy": answered}),
            )
            .tag("projectId", project)
            .tag("orcId", &orc_id)
            .tag(SIDE_QUEST_TAG, id)
            .emit(tx)?;
            let message_id = record_message(
                tx,
                &OrcMessage {
                    channel: "trigger",
                    direction: "inbound",
                    project_id: project,
                    kind: "side_quest",
                    body: json!({
                        "text": format!("Background thread \"{title}\" ({id}) finished: {status}. Result: {shown}"),
                        "side_quest_id": id,
                    }),
                    correlation_id: Some(id),
                    causation_id: Some(&parent_message),
                },
                &now,
            )?;
            Ok(Some(message_id))
        })?;
        let Some(message_id) = message_id else {
            return Ok(json!({"side_quest_id": id, "state": "already_finished"}));
        };
        self.dispatch_wake(project, &message_id);
        Ok(
            json!({"side_quest_id": id, "state": "finished", "status": status, "message_id": message_id}),
        )
    }

    /// The account and model the Orchestrator answered with last: who carries on its work
    /// (wake-ups, an agent's question) after a switch.
    pub(crate) fn orc_current_pin(
        &self,
        project: &str,
    ) -> Result<Option<tamma_providers::hub::ModelPin>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT last_provider, last_model FROM orc_state WHERE project_id = ?1",
                [project],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .optional()?
            .and_then(|(instance, model)| {
                Some(tamma_providers::hub::ModelPin {
                    instance_id: instance?,
                    model: model?,
                })
            }))
        })
    }

    /// Records the reading a switched Orchestrator did before it acted: one event per item,
    /// tagged with each active run so the run's timing shows it.
    pub(crate) fn record_reading(&self, r: &ReadRecord<'_>) -> Result<()> {
        let mut items = vec![("context", 1, r.context_chars)];
        items.extend(r.reading.items.iter().copied());
        self.tx(|tx| {
            for (item, entries, chars) in &items {
                let payload = json!({
                    "projectId": r.project, "orcId": r.orc_id, "messageId": r.message_id,
                    "item": item, "entries": entries, "chars": chars,
                    "contextTokens": r.context_tokens, "from": r.from, "to": r.to,
                    "startedAtMs": r.started_at_ms,
                });
                if r.reading.runs.is_empty() {
                    ev(CONTEXT_READ, payload.clone())
                        .tag("projectId", r.project)
                        .tag("orcId", r.orc_id)
                        .emit(tx)?;
                }
                for run in &r.reading.runs {
                    let mut payload = payload.clone();
                    payload["workflowId"] = json!(run);
                    ev(CONTEXT_READ, payload)
                        .tag("projectId", r.project)
                        .tag("orcId", r.orc_id)
                        .tag("workflowId", run)
                        .emit(tx)?;
                }
            }
            Ok(())
        })
    }
}

/// One switched turn's reading, to record ([`Workflows::record_reading`]).
pub(crate) struct ReadRecord<'a> {
    pub project: &'a str,
    pub orc_id: &'a str,
    pub message_id: &'a str,
    pub reading: &'a Reading,
    /// Characters of instructions, project facts and tools read first.
    pub context_chars: usize,
    /// Who answered last, and who answers now.
    pub from: &'a tamma_providers::hub::ModelPin,
    pub to: &'a tamma_providers::hub::ModelPin,
    /// The window the reading was sized to.
    pub context_tokens: u64,
    pub started_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_the_newest_rows_that_fit_oldest_first() {
        let rows = vec![
            "newest".to_owned(),
            "middle".to_owned(),
            "oldest".to_owned(),
        ];
        assert_eq!(fit(rows.clone(), 14), ["middle", "newest"]);
        assert_eq!(fit(rows.clone(), 100), ["oldest", "middle", "newest"]);
        // The row that does not fit is cut to what is left, never dropped to nothing.
        assert_eq!(fit(rows.clone(), 10), ["mi", "newest"]);
        assert_eq!(fit(rows, 4), ["new"]);
    }

    #[test]
    fn a_bigger_window_reads_more() {
        let small = reading_budget(context_tokens(Some("claude-haiku-4-5")));
        let large = reading_budget(context_tokens(Some("claude-opus-4-7")));
        assert_eq!(small, 200_000);
        assert!(large > small);
        // A model the table does not know, or none, reads as much as the median window allows.
        let typical = tamma_providers::pricing::Pricing::shipped()
            .typical_context_tokens()
            .unwrap();
        assert_eq!(context_tokens(Some("no-such-model")), typical);
        assert_eq!(context_tokens(None), typical);
    }
}
