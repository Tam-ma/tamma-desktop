//! D4-4 — the resident local orchestrator (`orc`).
//!
//! One durable actor per daemon (`orc_state.id = 1`) with a stable id that survives restarts
//! (`boots` counts them). It owns three ordered channels in `orc_messages`:
//!
//! * **chat** — user ↔ orc; each user message is one model turn through the [`ChatModel`]
//!   port, and proposed tool calls run only through the governed gateway below;
//! * **acceptance** — lifecycle acceptance requests and the orc's routing decisions (a fresh
//!   policy read, never a model turn: see `Workflows::route_acceptance`);
//! * **steer** — silent mirrors of direct sub-thread steering: recorded into the orc's context
//!   with **zero** orc turns and tokens.
//!
//! The orc *routes*; it never executes workflow stages, writes documents, answers human Task
//! View items or changes governance. Its toolset is closed: reads plus three governed
//! mutations (`workflow.start`, `workflow.cancel`, `schedule.run_now`) that call the same
//! application services clients use, with the orc as principal.
//!
//! [`ChatModel`]: crate::ports::ChatModel

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::{Decision, MCP_TOOL_INVOKE_KEY};
use crate::ports::{ChatRequest, ToolCall};
use crate::service::{new_id, receipt_lookup, receipt_store, stable_id, Workflows};

/// Largest accepted chat / steer text (characters).
pub const MAX_TEXT_CHARS: usize = 8_000;
/// Tool calls executed per chat turn.
pub const MAX_TOOL_CALLS: usize = 4;

/// One channel message.
#[derive(Debug, Clone)]
pub(crate) struct OrcMessage<'a> {
    pub channel: &'a str,
    pub direction: &'a str,
    pub project_id: &'a str,
    pub kind: &'a str,
    pub body: Value,
    pub correlation_id: Option<&'a str>,
    pub causation_id: Option<&'a str>,
}

/// Appends a message to the orc's ordered mailbox; returns its id.
pub(crate) fn record_message(conn: &Connection, m: &OrcMessage<'_>, now: &str) -> Result<String> {
    let id = new_id();
    conn.execute(
        "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
            correlation_id, causation_id, state, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'recorded', ?9)",
        params![
            id,
            m.channel,
            m.direction,
            m.project_id,
            m.kind,
            serde_json::to_string(&m.body)?,
            m.correlation_id,
            m.causation_id,
            now
        ],
    )?;
    Ok(id)
}

/// The orc's stable id (created on first use).
pub(crate) fn ensure_orc(conn: &Connection, now: &str) -> Result<String> {
    if let Some(id) = conn
        .query_row("SELECT orc_id FROM orc_state WHERE id = 1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    {
        return Ok(id);
    }
    let id = format!("orc-{}", new_id());
    conn.execute(
        "INSERT INTO orc_state (id, orc_id, created_at, boots, turns, tokens, updated_at)
         VALUES (1, ?1, ?2, 0, 0, 0, ?2)",
        params![id, now],
    )?;
    Ok(id)
}

fn orc_row(conn: &Connection) -> Result<Value> {
    Ok(conn.query_row(
        "SELECT orc_id, created_at, boots, turns, tokens, last_provider FROM orc_state WHERE id = 1",
        [],
        |r| {
            Ok(json!({
                "orc_id": r.get::<_, String>(0)?,
                "created_at": r.get::<_, String>(1)?,
                "boots": r.get::<_, i64>(2)?,
                "turns": r.get::<_, i64>(3)?,
                "tokens": r.get::<_, i64>(4)?,
                "last_provider": r.get::<_, Option<String>>(5)?,
            }))
        },
    )?)
}

/// `(name, governing action key, kind, description)`.
const TOOLS: &[(&str, Option<&str>, &str, &str)] = &[
    (
        "workflow.list",
        None,
        "read",
        "List workflows and their status.",
    ),
    (
        "workflow.status",
        None,
        "read",
        "Read one workflow's stages, gates and outputs.",
    ),
    ("task.inbox", None, "read", "Read pending Task View items."),
    (
        "document.lineage",
        None,
        "read",
        "Read a document's lineage or an issue's documents.",
    ),
    (
        "schedule.list",
        None,
        "read",
        "List schedules and their next runs.",
    ),
    (
        "governance.dial.get",
        None,
        "read",
        "Read the autonomy dial and policy.",
    ),
    (
        "provider.accounts",
        None,
        "read",
        "List provider accounts (redacted).",
    ),
    (
        "workflow.start",
        Some("platform-task:workflow.control"),
        "mutation",
        "Start a catalog workflow (the engine executes it).",
    ),
    (
        "workflow.cancel",
        Some("platform-task:workflow.control"),
        "mutation",
        "Cancel a workflow.",
    ),
    (
        "schedule.run_now",
        Some("platform-task:schedule.control"),
        "mutation",
        "Run a schedule now.",
    ),
    (
        "mcp.invoke",
        Some(MCP_TOOL_INVOKE_KEY),
        "mutation",
        "Invoke an MCP tool (always needs a human).",
    ),
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatParams {
    text: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SteerParams {
    source_message_id: Option<String>,
    sub_thread_id: String,
    text: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
}

fn bounded_text(text: &str) -> Result<String> {
    let t = text.trim();
    if t.is_empty() {
        return Err(WorkflowError::invalid("`text` must not be empty"));
    }
    if t.chars().count() > MAX_TEXT_CHARS {
        return Err(WorkflowError::invalid(format!(
            "`text` exceeds {MAX_TEXT_CHARS} characters"
        )));
    }
    Ok(t.to_owned())
}

/// Fields the orchestrator may set on `workflow.start`. Everything that selects code to run
/// or a place to run it (`repo_path`, `test_command`, `base_ref`), links a schedule occurrence
/// (`occurrence_id`), or changes execution mode (`wait`) stays with authenticated local callers:
/// model output must never choose a command line or a filesystem location.
const ORC_START_FIELDS: &[&str] = &[
    "definition_id",
    "issue_id",
    "project_id",
    "brief",
    "title",
    "dry_run",
    "command_id",
];

/// Builds the `workflow.start` params for an orc tool call, rejecting any field outside
/// [`ORC_START_FIELDS`] (an explicit failure the model can see, not a silent drop).
fn orc_start_args(args: &Value, project: &str) -> Result<Value> {
    let Some(obj) = args.as_object() else {
        return Err(WorkflowError::invalid("`workflow.start` takes an object"));
    };
    let mut refused: Vec<&str> = obj
        .keys()
        .map(String::as_str)
        .filter(|k| !ORC_START_FIELDS.contains(k))
        .collect();
    if !refused.is_empty() {
        refused.sort_unstable();
        return Err(WorkflowError::invalid(format!(
            "the orchestrator cannot set {} on `workflow.start` (allowed: {})",
            refused.join(", "),
            ORC_START_FIELDS.join(", ")
        )));
    }
    let mut out = args.clone();
    out["wait"] = json!(false);
    if out.get("project_id").is_none() {
        out["project_id"] = json!(project);
    }
    Ok(out)
}

impl Workflows {
    /// Restart hook: restores the resident orc (same id), counting the boot.
    pub(crate) fn orc_boot(&self) -> Result<Value> {
        let now = self.now();
        self.tx(|tx| {
            let orc_id = ensure_orc(tx, &now)?;
            tx.execute(
                "UPDATE orc_state SET boots = boots + 1, updated_at = ?1 WHERE id = 1",
                [&now],
            )?;
            let row = orc_row(tx)?;
            // Like the other startup reconcilers, a boot with nothing to restore appends
            // nothing; once the orc has context, every restart is a recorded fact.
            let messages: i64 =
                tx.query_row("SELECT COUNT(*) FROM orc_messages", [], |r| r.get(0))?;
            if messages > 0 {
                ev(
                    "ORC.AGENT.RESTORED",
                    json!({
                        "orcId": orc_id,
                        "boots": row["boots"],
                        "turns": row["turns"],
                        "messages": messages,
                        "status": "resident",
                    }),
                )
                .tag("orcId", &orc_id)
                .emit(tx)?;
            }
            Ok(row)
        })
    }

    /// `orc.status`.
    pub fn orc_status(&self) -> Result<Value> {
        let now = self.now();
        self.tx(|tx| {
            ensure_orc(tx, &now)?;
            let mut row = orc_row(tx)?;
            let count = |sql: &str| -> Result<i64> { Ok(tx.query_row(sql, [], |r| r.get(0))?) };
            row["pending_tasks"] =
                json!(count("SELECT COUNT(*) FROM tasks WHERE state = 'pending'")?);
            row["open_acceptance_gates"] = json!(count(
                "SELECT COUNT(*) FROM bookmarks WHERE gate = 'accept' AND closed_at IS NULL"
            )?);
            row["running_workflows"] = json!(count(
                "SELECT COUNT(*) FROM workflows WHERE status IN ('running', 'waiting')"
            )?);
            let mut channels = serde_json::Map::new();
            let mut stmt = tx.prepare(
                "SELECT channel, COUNT(*) FROM orc_messages GROUP BY channel ORDER BY channel",
            )?;
            for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (c, n) = r?;
                channels.insert(c, json!(n));
            }
            row["channels"] = Value::Object(channels);
            row["chat_model"] = json!(format!("{:?}", self.cfg.ports.chat)
                .split([' ', '{', '('])
                .next()
                .unwrap_or_default());
            Ok(row)
        })
    }

    /// `orc.tools`: the closed, governed toolset with each mutation's current decision.
    pub fn orc_tools(&self) -> Result<Value> {
        self.read(|c| {
            let mut tools = Vec::new();
            for (name, action, kind, description) in TOOLS {
                let decision = match action {
                    Some(a) => serde_json::to_value(crate::policy::decide(c, a)?.decision)?,
                    None => json!("automated"),
                };
                tools.push(json!({
                    "name": name,
                    "kind": kind,
                    "action_key": action,
                    "decision": decision,
                    "description": description,
                }));
            }
            Ok(json!({
                "tools": tools,
                "excluded": ["document.register", "task.respond", "governance.dial.set", "tool:shell_execute", "tool:file_write", "effect:git.push"],
            }))
        })
    }

    /// `orc.steer_mirror`: records a direct sub-thread steer into the orc's context without a
    /// turn (zero orc turns / tokens) and publishes the desktop steer event.
    pub fn orc_steer_mirror(&self, raw: Value) -> Result<Value> {
        let normalized = raw.clone();
        let p: SteerParams = parse(raw)?;
        stable_id("sub_thread_id", &p.sub_thread_id)?;
        let text = bounded_text(&p.text)?;
        let project = p.project_id.clone().unwrap_or_else(|| "default".into());
        let now = self.now();
        self.tx(|tx| {
            let receipt = match &p.command_id {
                Some(cid) => Some((
                    cid.clone(),
                    receipt_lookup(tx, "orc.steer_mirror", cid, &normalized)?,
                )),
                None => None,
            };
            if let Some((_, (_, Some(previous)))) = &receipt {
                return Ok(previous.clone());
            }
            let orc_id = ensure_orc(tx, &now)?;
            let message_id = record_message(
                tx,
                &OrcMessage {
                    channel: "steer",
                    direction: "inbound",
                    project_id: &project,
                    kind: "steer.mirror",
                    body: json!({"sub_thread_id": p.sub_thread_id, "agent": p.agent, "text": text}),
                    correlation_id: Some(&p.sub_thread_id),
                    causation_id: None,
                },
                &now,
            )?;
            tx.execute(
                "UPDATE orc_messages SET state = 'mirrored' WHERE message_id = ?1",
                [&message_id],
            )?;
            ev(
                "SUBTHREAD.STEER.SUBMITTED",
                json!({
                    "subThreadId": p.sub_thread_id,
                    "projectId": project,
                    "text": text,
                    "mentionsOrc": false,
                    "orcTokens": 0,
                    "steerEventId": p.source_message_id.as_ref().unwrap_or(&message_id),
                }),
            )
            .tag("projectId", &project)
            .tag("orcId", &orc_id)
            .emit(tx)?;
            let row = orc_row(tx)?;
            let response = json!({
                "message_id": message_id,
                "mirrored": true,
                "orc_turns": 0,
                "orc_tokens": 0,
                "orc": row,
            });
            if let Some((cid, (digest, None))) = &receipt {
                receipt_store(tx, "orc.steer_mirror", cid, digest, &response)?;
            }
            Ok(response)
        })
    }

    fn orc_prompt(&self, project: &str, text: &str) -> Result<String> {
        self.read(|c| {
            let pending: i64 = c.query_row("SELECT COUNT(*) FROM tasks WHERE state = 'pending'", [], |r| r.get(0))?;
            let running: i64 = c.query_row("SELECT COUNT(*) FROM workflows WHERE status IN ('running','waiting')", [], |r| r.get(0))?;
            let dial = crate::policy::load_policy(c)?.global_dial;
            let mut out = format!(
                "You are orc, the resident local orchestrator for project {project}. You route work and decisions; \
                 you never execute workflow stages, edit code or answer human decisions yourself.\n\
                 Status: {running} active workflow(s), {pending} pending human task(s), autonomy dial {dial}.\n\
                 Tools (reply with one JSON object per line: {{\"tool\": name, \"args\": {{…}}}}):\n"
            );
            for (name, action, _, description) in TOOLS {
                out.push_str(&format!("- {name}: {description}{}\n", action.map(|a| format!(" [governed by {a}]")).unwrap_or_default()));
            }
            out.push_str("Recent context (oldest first):\n");
            let mut stmt = c.prepare(
                "SELECT channel, kind, body FROM (SELECT seq, channel, kind, body FROM orc_messages
                 WHERE project_id = ?1 ORDER BY seq DESC LIMIT 12) ORDER BY seq",
            )?;
            for r in stmt.query_map([project], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
                let (channel, kind, body) = r?;
                let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let line = body["text"].as_str().map_or_else(|| body.to_string(), str::to_owned);
                out.push_str(&format!("[{channel}/{kind}] {}\n", line.chars().take(400).collect::<String>()));
            }
            out.push_str(&format!("User: {text}\n"));
            Ok(out)
        })
    }

    /// The governed tool gateway (the only path from model output to an action).
    fn orc_tool(
        &self,
        orc_id: &str,
        project: &str,
        call: &ToolCall,
        folder: Option<&std::path::Path>,
    ) -> Value {
        let Some((name, action, _, _)) = TOOLS.iter().find(|(n, ..)| *n == call.tool) else {
            return json!({"tool": call.tool, "status": "denied", "reason": "not in the orchestrator toolset"});
        };
        let principal = format!("orc:{orc_id}");
        if let Some(action) = action {
            let decision = match self.read(|c| crate::policy::decide(c, action)) {
                Ok(r) => r.decision,
                Err(e) => return json!({"tool": name, "status": "failed", "reason": e.message}),
            };
            match decision {
                Decision::Automated => {}
                Decision::Human => {
                    return json!({"tool": name, "status": "approval_required", "action_key": action, "reason": "a local human must approve this action"})
                }
                Decision::Denied => {
                    return json!({"tool": name, "status": "denied", "action_key": action, "reason": "disabled by policy"})
                }
            }
        }
        let args = if call.args.is_object() {
            call.args.clone()
        } else {
            json!({})
        };
        let result = match *name {
            "workflow.list" => self.workflow_list(args),
            "workflow.status" => self.workflow_status(args),
            "task.inbox" => self.task_inbox(args),
            "document.lineage" => self.document_lineage(args),
            "schedule.list" => self.schedule_list(args),
            "governance.dial.get" => self.governance_dial_get(),
            "provider.accounts" => Ok(self
                .cfg
                .ports
                .hub
                .as_ref()
                .map_or_else(|| json!({"accounts": []}), |h| h.list(false))),
            "workflow.start" => match orc_start_args(&args, project) {
                Ok(mut args) => {
                    if let Some(path) = folder {
                        args["repo_path"] = json!(path);
                        args["project_id"] = json!(project);
                    }
                    self.workflow_start(args, &principal)
                }
                Err(e) => Err(e),
            },
            "workflow.cancel" => self.workflow_cancel(args, &principal),
            "schedule.run_now" => {
                // Fires a human-defined schedule with its stored params; never blocks the turn.
                let mut args = args;
                args["wait"] = json!(false);
                self.schedule_run_now(args, &principal)
            }
            _ => Err(WorkflowError::invalid("unsupported tool")),
        };
        match result {
            Ok(v) => json!({"tool": name, "status": "completed", "result": v}),
            Err(e) => json!({"tool": name, "status": "failed", "reason": e.message}),
        }
    }

    /// `orc.chat`: one user message → one orc turn (+ governed tool calls) → one reply.
    pub fn orc_chat(&self, raw: Value, principal: &str) -> Result<Value> {
        self.orc_chat_in_project(raw, principal, None)
    }

    pub fn orc_chat_in_project(
        &self,
        raw: Value,
        principal: &str,
        folder: Option<std::path::PathBuf>,
    ) -> Result<Value> {
        let normalized = raw.clone();
        let p: ChatParams = parse(raw)?;
        let text = bounded_text(&p.text)?;
        let project = p.project_id.clone().unwrap_or_else(|| "default".into());
        stable_id("project_id", &project)?;
        let now = self.now();
        let (orc_id, message_id, replay) = self.tx(|tx| {
            if let Some(cid) = &p.command_id {
                if let (_, Some(previous)) = receipt_lookup(tx, "orc.chat", cid, &normalized)? {
                    return Ok((String::new(), String::new(), Some(previous)));
                }
            }
            let orc_id = ensure_orc(tx, &now)?;
            let id = record_message(
                tx,
                &OrcMessage {
                    channel: "chat",
                    direction: "inbound",
                    project_id: &project,
                    kind: "user",
                    body: json!({"text": text, "author": principal}),
                    correlation_id: p.command_id.as_deref(),
                    causation_id: None,
                },
                &now,
            )?;
            ev(
                "ORC.MESSAGE.SUBMITTED",
                json!({"projectId": project, "text": text, "author": "user", "messageId": id}),
            )
            .tag("projectId", &project)
            .tag("orcId", &orc_id)
            .emit(tx)?;
            Ok((orc_id, id, None))
        })?;
        if let Some(previous) = replay {
            let mut previous = previous;
            previous["replayed"] = json!(true);
            return Ok(previous);
        }
        let prompt = self.orc_prompt(&project, &text)?;
        let cwd = self.read(|c| Ok(c.query_row(
            "SELECT json_extract(params, '$.repo_path') FROM workflows WHERE project_id = ?1 AND json_extract(params, '$.repo_path') IS NOT NULL ORDER BY created_at DESC LIMIT 1",
            [&project], |r| r.get::<_, String>(0),
        ).optional()?))?.map(std::path::PathBuf::from);
        let req = ChatRequest {
            cwd: folder.clone().or(cwd),
            message_id: message_id.clone(),
            project_id: project.clone(),
            prompt,
            text: text.clone(),
        };
        let (reply_text, tool_results, provider, tokens, failure) = match self.cfg.ports.chat.reply(&req) {
            Ok(reply) => {
                let results: Vec<Value> = reply
                    .tool_calls
                    .iter()
                    .take(MAX_TOOL_CALLS)
                    .map(|call| self.orc_tool(&orc_id, &project, call, folder.as_deref()))
                    .collect();
                (reply.text, results, reply.provider_instance_id, reply.output_tokens, None)
            }
            Err(e) => (format!("The orchestrator model is unavailable right now ({}). Your message is recorded.", e.message), Vec::new(), None, 0, Some(e.reason.unwrap_or_else(|| "unavailable".into()))),
        };
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE orc_state SET turns = turns + 1, tokens = tokens + ?1,
                    last_provider = COALESCE(?2, last_provider), updated_at = ?3 WHERE id = 1",
                params![i64::try_from(tokens).unwrap_or(i64::MAX), provider, now],
            )?;
            for r in &tool_results {
                let ty = match r["status"].as_str() {
                    Some("completed") => "ORC.TOOL.COMPLETED",
                    Some("approval_required") => "ORC.TOOL.APPROVAL_REQUIRED",
                    Some("denied") => "ORC.TOOL.DENIED",
                    _ => "ORC.TOOL.FAILED",
                };
                ev(ty, json!({"orcId": orc_id, "projectId": project, "tool": r["tool"], "messageId": message_id, "reason": r["reason"], "actionKey": r["action_key"]}))
                    .tag("projectId", &project)
                    .tag("orcId", &orc_id)
                    .emit(tx)?;
            }
            let reply_id = record_message(tx, &OrcMessage {
                channel: "chat",
                direction: "outbound",
                project_id: &project,
                kind: if failure.is_none() { "orc" } else { "orc.unavailable" },
                body: json!({"text": reply_text, "tool_results": tool_results.len()}),
                correlation_id: p.command_id.as_deref(),
                causation_id: Some(&message_id),
            }, &now)?;
            ev("ORC.MESSAGE.APPENDED", json!({"projectId": project, "text": reply_text, "author": "orc", "failure": failure, "messageId": reply_id, "inReplyTo": message_id}))
                .tag("projectId", &project)
                .tag("orcId", &orc_id)
                .emit(tx)?;
            let row = orc_row(tx)?;
            let response = json!({
                "message_id": message_id,
                "reply_id": reply_id,
                "reply": reply_text,
                "tool_results": tool_results,
                "orc": row,
                "replayed": false,
            });
            if let Some(cid) = &p.command_id {
                let (digest, _) = receipt_lookup(tx, "orc.chat", cid, &normalized)?;
                receipt_store(tx, "orc.chat", cid, &digest, &response)?;
            }
            Ok(response)
        })
    }
}
