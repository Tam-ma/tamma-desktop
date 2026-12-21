//! `tamma chat`: message a project's Orchestrator (`orc.chat`), read chat history, check
//! Orchestrator status (`orc.status`), and inspect or dismiss start proposals
//! (`orc.start_proposal`, `orc.dismiss_start`).
//!
//! A thin client over `tammad`: every security, governance, and redaction boundary stays intact.

use std::fmt::Write as _;
use std::io::{IsTerminal as _, Read as _};

use serde_json::{json, Map, Value};
use tamma_core::event::{tag_keys, Tag};
use tamma_core::{EventFilter, EventType, Seq, StoredEvent};

use crate::cli::ChatArgs;
use crate::commands::{Ctx, Outcome};
use crate::exit::CliError;
use crate::format;
use crate::model;
use crate::ops;
use crate::session::Session;

/// Default project id when none is registered (matches `tamma_workflows::orc::DEFAULT_PROJECT`).
const DEFAULT_PROJECT: &str = "default";

/// Upper bound when reading a chat message from stdin (guards against unbounded input).
const MAX_STDIN_BYTES: u64 = 1024 * 1024;

/// Tools in `orc.chat` `tool_results` whose completion means a workflow was actually started
/// or resumed (excluding read-only lookups, cancellations, and questions).
const START_OR_RESUME_TOOLS: &[&str] = &[
    "workflow.start",
    "workflow.resume",
    "schedule.run_now",
    "issue.work",
];

/// Event types that compose a project's Orchestrator chat thread (matching Desktop's projection).
const CHAT_HISTORY_TYPES: &[&str] = &[
    "ORC.MESSAGE.SUBMITTED",
    "ORC.MESSAGE.APPENDED",
    "ORC.TOOL.APPROVAL_REQUIRED",
    "ORC.TOOL.COMPLETED",
    "ORC.TOOL.DENIED",
    "ORC.TOOL.FAILED",
    "ORC.START.DISMISSED",
    "ORC.WORK.NOT_STARTED",
];

pub async fn run(ctx: &Ctx, args: &ChatArgs) -> Result<Outcome, CliError> {
    if args.status {
        return status(ctx, args.project.as_deref()).await;
    }
    if args.history {
        return history(ctx, args.project.as_deref(), args.limit).await;
    }
    if let Some(proposal_id) = &args.proposal {
        return inspect_proposal(ctx, args.project.as_deref(), proposal_id).await;
    }
    if let Some(proposal_id) = &args.dismiss_proposal {
        return dismiss_proposal(ctx, args.project.as_deref(), proposal_id).await;
    }
    send_message(ctx, args).await
}

fn clean_id<'a>(raw: &'a str, flag: &str) -> Result<&'a str, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage(format!(
            "give a non-empty value for {flag}"
        )));
    }
    Ok(trimmed)
}

fn read_bounded_utf8<R: std::io::Read>(reader: R, max_bytes: u64) -> Result<String, CliError> {
    let mut bytes = Vec::new();
    reader
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| CliError::usage(format!("cannot read chat message from stdin: {e}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err(CliError::usage(format!(
            "chat message on stdin exceeds {max_bytes} bytes"
        )));
    }
    String::from_utf8(bytes)
        .map_err(|e| CliError::usage(format!("chat message on stdin is not valid UTF-8: {e}")))
}

fn read_stdin_text() -> Result<String, CliError> {
    read_bounded_utf8(std::io::stdin(), MAX_STDIN_BYTES)
}

fn resolve_message_text(args: &ChatArgs) -> Result<String, CliError> {
    let raw = if let Some(text) = args.text.as_deref().or(args.message.as_deref()) {
        text.to_owned()
    } else if args.stdin {
        read_stdin_text()?
    } else if !std::io::stdin().is_terminal() {
        let piped = read_stdin_text()?;
        if piped.trim().is_empty() {
            return Err(CliError::usage(
                "give a message as TEXT, --message, or --stdin (or pass --history / --status)",
            ));
        }
        piped
    } else {
        return Err(CliError::usage(
            "give a message as TEXT, --message, or --stdin (or pass --history / --status)",
        ));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("chat message must not be empty"));
    }
    Ok(trimmed.to_owned())
}

/// Resolves `--project` or picks the sole registered project, a unique project matching the
/// current working directory's folder name, or `default` when no projects are registered.
pub(crate) async fn resolve_project(
    s: &mut Session,
    explicit: Option<&str>,
) -> Result<String, CliError> {
    if let Some(p) = explicit {
        return Ok(clean_id(p, "--project")?.to_owned());
    }
    let m = model::load(&mut s.client).await?;
    let cwd_name = std::env::current_dir()
        .ok()
        .and_then(|d| d.file_name().and_then(|n| n.to_str()).map(str::to_owned));
    let active: Vec<(&str, Option<String>)> = m
        .rows(model::PROJECTS)
        .filter(|r| r.status != "registration_removed")
        .map(|r| (r.id.as_str(), model::text(&r.state, &["name", "title"])))
        .collect();
    pick_project(&active, cwd_name.as_deref())
}

fn pick_project(
    active: &[(&str, Option<String>)],
    cwd_name: Option<&str>,
) -> Result<String, CliError> {
    match active {
        [] => Ok(DEFAULT_PROJECT.to_owned()),
        [(only, _)] => Ok((*only).to_owned()),
        many => {
            if let Some(dir) = cwd_name {
                let matches: Vec<&str> = many
                    .iter()
                    .filter(|(_, name)| name.as_deref() == Some(dir))
                    .map(|(id, _)| *id)
                    .collect();
                if let [one] = matches.as_slice() {
                    return Ok((*one).to_owned());
                }
            }
            Err(CliError::usage(
                "multiple projects are registered; specify one with --project <ID>",
            ))
        }
    }
}

fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Extracts `(proposal_id, proposal_details)` from a redacted `orc.chat` response.
///
/// `orc.chat` places start proposals inside `tool_results[i]` (`status: "approval_required"`,
/// `proposal_id`, `flow_kind`, `flow_title`, `action_key`, `next`). Top-level `proposal_id` and
/// any `proposal` details object are also honored if present.
fn extract_proposal(chat: &Value, project_id: &str) -> (Option<String>, Option<Value>) {
    let from_tool = chat
        .get("tool_results")
        .and_then(Value::as_array)
        .and_then(|results| {
            results.iter().rev().find(|r| {
                r.get("status").and_then(Value::as_str) == Some("approval_required")
                    && r.get("dry_run") != Some(&Value::Bool(true))
                    && r.get("result").and_then(|res| res.get("dry_run"))
                        != Some(&Value::Bool(true))
                    && non_empty_str(r, "proposal_id").is_some()
            })
        });

    let (proposal_id, source) = if let Some(entry) = from_tool {
        let Some(id) = non_empty_str(entry, "proposal_id") else {
            return (None, None);
        };
        (id.to_owned(), Some(entry))
    } else if let Some(id) = non_empty_str(chat, "proposal_id") {
        (id.to_owned(), None)
    } else {
        return (None, None);
    };

    let mut details = Map::new();
    details.insert("proposal_id".into(), json!(proposal_id));
    details.insert("project_id".into(), json!(project_id));

    if let Some(entry) = source {
        for key in [
            "tool",
            "status",
            "flow_kind",
            "flow_title",
            "action_key",
            "next",
        ] {
            if let Some(val) = entry.get(key).filter(|v| !v.is_null()) {
                details.insert(key.into(), val.clone());
            }
        }
        if let Some(nested) = entry.get("proposal").and_then(Value::as_object) {
            for (k, v) in nested {
                if !v.is_null() && !details.contains_key(k) {
                    details.insert(k.clone(), v.clone());
                }
            }
        }
    }
    if let Some(nested) = chat.get("proposal").and_then(Value::as_object) {
        for (k, v) in nested {
            if !v.is_null() && !details.contains_key(k) {
                details.insert(k.clone(), v.clone());
            }
        }
    }

    (Some(proposal_id), Some(Value::Object(details)))
}

/// Extracts a started or resumed `workflow_id` from a redacted `orc.chat` response.
///
/// Ignores dry runs (`dry_run: true`) which plan without starting a workflow.
fn extract_workflow_id(chat: &Value) -> Option<String> {
    if let Some(id) = non_empty_str(chat, "workflow_id") {
        return Some(id.to_owned());
    }
    if let Some(results) = chat.get("tool_results").and_then(Value::as_array) {
        for entry in results.iter().rev() {
            let Some(tool) = entry.get("tool").and_then(Value::as_str) else {
                continue;
            };
            if !START_OR_RESUME_TOOLS.contains(&tool) {
                continue;
            }
            if entry.get("dry_run") == Some(&Value::Bool(true))
                || entry.get("result").and_then(|r| r.get("dry_run")) == Some(&Value::Bool(true))
            {
                continue;
            }
            if entry.get("status").and_then(Value::as_str) != Some("completed") {
                continue;
            }
            if let Some(id) = entry
                .get("result")
                .and_then(|r| non_empty_str(r, "workflow_id"))
                .or_else(|| non_empty_str(entry, "workflow_id"))
            {
                return Some(id.to_owned());
            }
        }
    }
    if let Some(intake) = chat.get("intake") {
        if intake.get("status").and_then(Value::as_str) == Some("completed") {
            if let Some(id) = intake
                .get("result")
                .and_then(|r| non_empty_str(r, "workflow_id"))
            {
                return Some(id.to_owned());
            }
        }
    }
    None
}

fn format_chat_human(
    project_id: &str,
    reply: &str,
    proposal_id: Option<&str>,
    proposal: Option<&Value>,
    workflow_id: Option<&str>,
) -> String {
    let mut out = String::new();
    let reply = format::sanitize(reply, true);
    if !reply.trim().is_empty() {
        out.push_str(reply.trim_end());
    }
    if let Some(pid) = proposal_id {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let flow = proposal
            .and_then(|p| non_empty_str(p, "flow_title").or_else(|| non_empty_str(p, "flow_kind")));
        match flow {
            Some(f) => {
                let _ = writeln!(
                    out,
                    "proposal_id: {} ({})",
                    format::clean(pid),
                    format::clean(f)
                );
            }
            None => {
                let _ = writeln!(out, "proposal_id: {}", format::clean(pid));
            }
        }
        let _ = write!(
            out,
            "approve:     tamma unattended approve-start --project {} --proposal {}",
            format::clean(project_id),
            format::clean(pid)
        );
    }
    if let Some(wf) = workflow_id {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let _ = write!(out, "workflow_id: {}", format::clean(wf));
    }
    if out.is_empty() {
        out.push_str("(empty reply)");
    }
    out
}

/// How often `tamma chat` looks for a tool call of the Orchestrator's turn waiting for the person.
const APPROVAL_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// The approvals in `now` that were not waiting `before` the message was sent.
fn new_approvals(before: &[Value], now: Vec<Value>) -> Vec<Value> {
    now.into_iter()
        .filter(|r| !before.iter().any(|b| b["id"] == r["id"]))
        .collect()
}

/// What `tamma chat` says when the Orchestrator's turn waits for the person's approval.
fn waiting_human(project_id: &str, waiting: &[Value]) -> String {
    let mut out = format!(
        "The Orchestrator ({project_id}) is waiting for your approval before it can reply:\n"
    );
    for w in waiting {
        let _ = writeln!(
            out,
            "  {}  {}",
            w["id"].as_str().unwrap_or_default(),
            w["tool"].as_str().unwrap_or("a tool call")
        );
    }
    out.push_str(
        "Answer it in Tamma Desktop, or with `tamma unattended approvals answer <ID> allow|deny` \
         in an unattended folder. Its reply then shows in `tamma chat --history`.",
    );
    out
}

async fn send_message(ctx: &Ctx, args: &ChatArgs) -> Result<Outcome, CliError> {
    let text = resolve_message_text(args)?;
    let explicit_project = args
        .project
        .as_deref()
        .map(|p| clean_id(p, "--project"))
        .transpose()?;
    let command_id = args
        .command_id
        .as_deref()
        .map(|c| clean_id(c, "--command-id"))
        .transpose()?;
    let run_id = args
        .run_id
        .as_deref()
        .map(|r| clean_id(r, "--run-id"))
        .transpose()?;

    crate::governance::refuse_agent_session("send chat messages as the person")?;

    let mut s = ctx.session().await?;
    ops::require(&s, "workflows", "`tamma chat`")?;
    let project_id = resolve_project(&mut s, explicit_project).await?;

    let mut params = json!({
        "project_id": project_id,
        "text": text,
    });
    if let Some(cid) = command_id {
        params["command_id"] = json!(cid);
    }
    if let Some(rid) = run_id {
        params["run_id"] = json!(rid);
    }

    // The Orchestrator's turn may stop on a tool call only the person can allow. Desktop shows
    // that card at once; this call would wait for the whole turn, so the person could never
    // answer it until the approval timed out (Tabby i22t: 5 minutes, then denied). So: return
    // as soon as a new approval waits in this project, and let the turn go on.
    let waiting = async {
        let Ok(mut poll) = ctx.session().await else {
            return std::future::pending().await;
        };
        let before = crate::unattended::tool_approvals(&mut poll, Some(&project_id))
            .await
            .unwrap_or_default();
        loop {
            tokio::time::sleep(APPROVAL_POLL).await;
            let new = new_approvals(
                &before,
                crate::unattended::tool_approvals(&mut poll, Some(&project_id))
                    .await
                    .unwrap_or_default(),
            );
            if !new.is_empty() {
                return new;
            }
        }
    };
    let raw = tokio::select! {
        raw = s.client.call("orc.chat", params) => raw?,
        new = waiting => {
            let human = waiting_human(&project_id, &new);
            return Ok(Outcome::ok(
                "chat",
                json!({
                    "project_id": project_id,
                    "waiting_for_approval": new,
                    "reply": Value::Null,
                }),
                human,
            ));
        }
    };
    let chat = format::redacted(&raw);
    let reply = chat
        .get("reply")
        .and_then(Value::as_str)
        .or_else(|| chat.get("text").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned();
    let (proposal_id, proposal) = extract_proposal(&chat, &project_id);
    let workflow_id = extract_workflow_id(&chat);

    let mut body = json!({
        "project_id": project_id,
        "reply": reply,
        "proposal_id": proposal_id,
        "workflow_id": workflow_id,
        "chat": chat,
    });
    if let Some(p) = &proposal {
        body["proposal"] = p.clone();
    }
    if let Some(id) = non_empty_str(&body["chat"], "message_id").map(str::to_owned) {
        body["message_id"] = json!(id);
    }
    if let Some(id) = non_empty_str(&body["chat"], "reply_id").map(str::to_owned) {
        body["reply_id"] = json!(id);
    }
    if let Some(replayed) = body["chat"].get("replayed").and_then(Value::as_bool) {
        body["replayed"] = json!(replayed);
    }
    if body["chat"].get("unavailable") == Some(&Value::Bool(true)) {
        body["unavailable"] = json!(true);
    }

    let human = format_chat_human(
        &project_id,
        &reply,
        proposal_id.as_deref(),
        proposal.as_ref(),
        workflow_id.as_deref(),
    );
    Ok(Outcome::ok("chat", body, human))
}

fn history_filter(project_id: &str) -> Result<EventFilter, CliError> {
    let types = CHAT_HISTORY_TYPES
        .iter()
        .map(|ty| EventType::parse(ty))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(EventFilter {
        types,
        tags: vec![Tag::new(tag_keys::PROJECT_ID, project_id)?],
    })
}

fn history_entry(e: &StoredEvent, pending_proposal: &mut Option<String>) -> Value {
    let payload = format::redacted(&e.payload);
    let ty = e.event_type.as_str();
    let mut item = json!({
        "seq": e.seq,
        "at": e.recorded_at,
        "event_type": ty,
    });
    match ty {
        "ORC.MESSAGE.SUBMITTED" => {
            item["kind"] = json!("user");
            item["author"] = json!(non_empty_str(&payload, "author").unwrap_or("user"));
            if let Some(t) = payload.get("text").and_then(Value::as_str) {
                item["text"] = json!(t);
            }
            if let Some(id) = non_empty_str(&payload, "messageId") {
                item["message_id"] = json!(id);
            }
            if let Some(cid) = non_empty_str(&payload, "commandId") {
                item["command_id"] = json!(cid);
            }
        }
        "ORC.MESSAGE.APPENDED" => {
            item["kind"] = json!("orc");
            item["author"] = json!(non_empty_str(&payload, "author").unwrap_or("orc"));
            if let Some(t) = payload.get("text").and_then(Value::as_str) {
                item["text"] = json!(t);
            }
            if let Some(id) = non_empty_str(&payload, "messageId") {
                item["message_id"] = json!(id);
            }
            if let Some(in_reply_to) = non_empty_str(&payload, "inReplyTo") {
                item["in_reply_to"] = json!(in_reply_to);
            }
            if let Some(failure) = non_empty_str(&payload, "failure") {
                item["failure"] = json!(failure);
            }
            if payload.get("asks") == Some(&Value::Bool(true)) {
                item["asks"] = json!(true);
            }
        }
        "ORC.TOOL.APPROVAL_REQUIRED" => {
            let pid = non_empty_str(&payload, "proposalId").map(str::to_owned);
            if let Some(pid) = &pid {
                *pending_proposal = Some(pid.clone());
                item["kind"] = json!("proposal");
                item["proposal_id"] = json!(pid);
            } else {
                item["kind"] = json!("tool");
            }
            item["status"] = json!("approval_required");
            copy_history_tool_fields(&payload, &mut item);
        }
        "ORC.TOOL.COMPLETED" | "ORC.TOOL.DENIED" | "ORC.TOOL.FAILED" => {
            let dry_run = payload.get("dryRun") == Some(&Value::Bool(true));
            if ty == "ORC.TOOL.COMPLETED"
                && payload.get("tool").and_then(Value::as_str) == Some("workflow.start")
                && !dry_run
            {
                *pending_proposal = None;
            }
            item["kind"] = json!("tool");
            item["status"] = json!(match ty {
                "ORC.TOOL.COMPLETED" => "completed",
                "ORC.TOOL.DENIED" => "denied",
                _ => "failed",
            });
            copy_history_tool_fields(&payload, &mut item);
        }
        "ORC.START.DISMISSED" => {
            item["kind"] = json!("dismissed");
            if let Some(pid) = non_empty_str(&payload, "proposalId") {
                if pending_proposal.as_deref() == Some(pid) {
                    *pending_proposal = None;
                }
                item["proposal_id"] = json!(pid);
            }
        }
        _ => {
            item["kind"] = json!("not_started");
            if let Some(code) = non_empty_str(&payload, "code") {
                item["code"] = json!(code);
            }
        }
    }
    item
}

/// The Orchestrator's open questions to the person, one per project at most: the project's
/// last chat question (an Orchestrator message with `asks`) that the person has not written
/// after. Other Orchestrator messages (progress notes) neither open nor close a question.
/// `tamma inbox` lists each as a pending item, so a client polling the inbox sees that a
/// question waits on the person (Tabby i16t: a requirements question sat in chat for 5 minutes
/// while the inbox showed nothing pending).
pub(crate) fn open_questions(events: &[StoredEvent]) -> Vec<model::InboxItem> {
    let mut last: std::collections::BTreeMap<&str, Option<&StoredEvent>> =
        std::collections::BTreeMap::new();
    for e in events {
        let Some(project) = e.payload.get("projectId").and_then(Value::as_str) else {
            continue;
        };
        match e.event_type.as_str() {
            // One written before the question was asked leaves it open.
            "ORC.MESSAGE.SUBMITTED"
                if e.payload.get("beforeQuestion") != Some(&Value::Bool(true)) =>
            {
                last.insert(project, None);
            }
            "ORC.MESSAGE.APPENDED" if e.payload.get("asks") == Some(&Value::Bool(true)) => {
                last.insert(project, Some(e));
            }
            _ => {}
        }
    }
    last.into_values()
        .flatten()
        .map(|e| {
            let text = e.payload.get("text").and_then(Value::as_str).unwrap_or("");
            let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            let title: String = first.chars().take(160).collect();
            model::InboxItem {
                id: non_empty_str(&e.payload, "messageId")
                    .map_or_else(|| format!("chat-{}", e.seq), str::to_owned),
                kind: "question",
                state: "pending".to_owned(),
                pill: "pending",
                title: format!("Orchestrator asks in chat: {}", format::clean(&title)),
                workflow_id: non_empty_str(&e.payload, "workflowId").map(str::to_owned),
                created_seq: e.seq,
                last_seq: e.seq,
                updated_at: e.recorded_at.clone(),
            }
        })
        .collect()
}

/// The events [`open_questions`] reads.
pub(crate) fn question_filter() -> Result<EventFilter, CliError> {
    Ok(EventFilter {
        types: vec![
            EventType::parse("ORC.MESSAGE.SUBMITTED")?,
            EventType::parse("ORC.MESSAGE.APPENDED")?,
        ],
        tags: Vec::new(),
    })
}

fn copy_history_tool_fields(payload: &Value, dst: &mut Value) {
    for (src_key, dst_key) in [
        ("tool", "tool"),
        ("proposalId", "proposal_id"),
        ("workflowId", "workflow_id"),
        ("flowKind", "flow_kind"),
        ("flowTitle", "flow_title"),
        ("actionKey", "action_key"),
        ("reason", "reason"),
        ("code", "code"),
    ] {
        if let Some(val) = non_empty_str(payload, src_key) {
            dst[dst_key] = json!(val);
        }
    }
    if payload.get("dryRun") == Some(&Value::Bool(true)) {
        dst["dry_run"] = json!(true);
    }
}

fn format_history_line(item: &Value) -> String {
    let at = format::short_time(item["at"].as_str().unwrap_or_default());
    match item["kind"].as_str().unwrap_or_default() {
        "user" => format!(
            "[{at}] you: {}",
            format::sanitize(item["text"].as_str().unwrap_or_default(), true)
        ),
        "orc" => format!(
            "[{at}] tamma: {}",
            format::sanitize(item["text"].as_str().unwrap_or_default(), true)
        ),
        "proposal" => {
            let pid = ops::cell(item, &["proposal_id"]);
            let flow = non_empty_str(item, "flow_title")
                .or_else(|| non_empty_str(item, "flow_kind"))
                .map(format::clean);
            match flow {
                Some(f) => format!("[{at}] [proposal {pid}] {f}"),
                None => format!("[{at}] [proposal {pid}]"),
            }
        }
        "dismissed" => format!(
            "[{at}] [dismissed] proposal {}",
            ops::cell(item, &["proposal_id"])
        ),
        "tool" => {
            let tool = ops::cell(item, &["tool"]);
            let status = ops::cell(item, &["status"]);
            if let Some(wf) = non_empty_str(item, "workflow_id") {
                format!(
                    "[{at}] [tool {tool}] {status} workflow {}",
                    format::clean(wf)
                )
            } else if let Some(reason) = non_empty_str(item, "reason") {
                format!("[{at}] [tool {tool}] {status}: {}", format::clean(reason))
            } else {
                format!("[{at}] [tool {tool}] {status}")
            }
        }
        _ => format!(
            "[{at}] [not_started] {}",
            ops::cell(item, &["code", "event_type"])
        ),
    }
}

async fn history(ctx: &Ctx, project: Option<&str>, limit: usize) -> Result<Outcome, CliError> {
    let explicit_project = project.map(|p| clean_id(p, "--project")).transpose()?;
    let mut s = ctx.session().await?;
    ops::require(&s, "workflows", "`tamma chat --history`")?;
    let project_id = resolve_project(&mut s, explicit_project).await?;
    let filter = history_filter(&project_id)?;
    let mut events = Vec::new();
    let head = model::replay_pages(&mut s.client, filter, Seq::ZERO, None, None, |page| {
        events.extend(page.events.iter().cloned());
    })
    .await?;

    let mut pending_proposal = None;
    let all_items: Vec<Value> = events
        .iter()
        .map(|e| history_entry(e, &mut pending_proposal))
        .collect();
    let total = all_items.len();
    let start = total.saturating_sub(limit);
    let messages = all_items[start..].to_vec();

    let mut human = if messages.is_empty() {
        format!("no chat history for project {}", format::clean(&project_id))
    } else {
        messages
            .iter()
            .map(format_history_line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Some(pid) = &pending_proposal {
        let _ = write!(
            human,
            "\n\npending proposal_id: {}\napprove:             tamma unattended approve-start --project {} --proposal {}",
            format::clean(pid),
            format::clean(&project_id),
            format::clean(pid)
        );
    }

    Ok(Outcome::ok(
        "chat.history",
        json!({
            "project_id": project_id,
            "head": head,
            "total": total,
            "count": messages.len(),
            "pending_proposal_id": pending_proposal,
            "messages": messages,
        }),
        human,
    ))
}

async fn status(ctx: &Ctx, project: Option<&str>) -> Result<Outcome, CliError> {
    let explicit_project = project.map(|p| clean_id(p, "--project")).transpose()?;
    let mut s = ctx.session().await?;
    ops::require(&s, "workflows", "`tamma chat --status`")?;
    let params = match explicit_project {
        Some(id) => json!({"project_id": id}),
        None => json!({}),
    };
    let v = format::redacted(&s.client.call("orc.status", params).await?);

    if let Some(id) = explicit_project {
        let human = format!(
            "project {} · orc {} · {} turn(s) · {} running workflow(s) · {} pending task(s) · model {}",
            format::clean(id),
            ops::cell(&v, &["orc_id"]),
            ops::cell(&v, &["turns"]),
            ops::cell(&v, &["running_workflows"]),
            ops::cell(&v, &["pending_tasks"]),
            ops::cell(&v, &["chat_model"]),
        );
        Ok(Outcome::ok(
            "chat.status",
            json!({"project_id": id, "status": v}),
            human,
        ))
    } else {
        let projects = v
            .get("projects")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let human = ops::table_of(
            &projects,
            &[
                ("PROJECT", &["project_id"]),
                ("ORC", &["orc_id"]),
                ("TURNS", &["turns"]),
                ("RUNNING", &["running_workflows"]),
                ("PENDING", &["pending_tasks"]),
            ],
            "no active project orchestrators",
        );
        Ok(Outcome::ok(
            "chat.status",
            json!({
                "projects": projects,
                "chat_model": v.get("chat_model").cloned().unwrap_or(Value::Null),
                "status": v,
            }),
            human,
        ))
    }
}

async fn inspect_proposal(
    ctx: &Ctx,
    project: Option<&str>,
    proposal_id: &str,
) -> Result<Outcome, CliError> {
    let explicit_project = project.map(|p| clean_id(p, "--project")).transpose()?;
    let proposal_id = clean_id(proposal_id, "--proposal")?;
    crate::governance::refuse_agent_session("inspect start proposals")?;

    let mut s = ctx.session().await?;
    ops::require(&s, "workflows", "`tamma chat --proposal`")?;
    let project_id = resolve_project(&mut s, explicit_project).await?;

    let v = format::redacted(
        &s.client
            .call(
                "orc.start_proposal",
                json!({"project_id": project_id, "proposal_id": proposal_id}),
            )
            .await?,
    );

    let mut human = format!(
        "proposal {} · {} · project {}",
        format::clean(proposal_id),
        ops::cell(&v, &["state"]),
        format::clean(&project_id),
    );
    for (label, keys) in [
        ("flow", &["flow_title", "flow_kind"][..]),
        ("title", &["title"][..]),
        ("brief", &["brief"][..]),
        ("folder", &["repo_path"][..]),
    ] {
        let cell = ops::cell(&v, keys);
        if cell != "-" {
            let _ = write!(human, "\n  {label:<12} {cell}");
        }
    }
    for (label, key) in [("test", "test_command"), ("lint", "lint_command")] {
        if let Some(cmd) = v.get(key).filter(|c| !c.is_null()) {
            let _ = write!(human, "\n  {label:<12} {}", format::clean(&cmd.to_string()));
        }
    }
    if v.get("state").and_then(Value::as_str) == Some("recorded") {
        let _ = write!(
            human,
            "\n\napprove: tamma unattended approve-start --project {} --proposal {}",
            format::clean(&project_id),
            format::clean(proposal_id)
        );
    }

    Ok(Outcome::ok(
        "chat.proposal",
        json!({
            "project_id": project_id,
            "proposal_id": proposal_id,
            "proposal": v,
        }),
        human,
    ))
}

async fn dismiss_proposal(
    ctx: &Ctx,
    project: Option<&str>,
    proposal_id: &str,
) -> Result<Outcome, CliError> {
    let explicit_project = project.map(|p| clean_id(p, "--project")).transpose()?;
    let proposal_id = clean_id(proposal_id, "--dismiss-proposal")?;
    crate::governance::refuse_agent_session("dismiss workflow starts")?;

    let mut s = ctx.session().await?;
    ops::require(&s, "workflows", "`tamma chat --dismiss-proposal`")?;
    let project_id = resolve_project(&mut s, explicit_project).await?;

    let v = format::redacted(
        &s.client
            .call(
                "orc.dismiss_start",
                json!({"project_id": project_id, "proposal_id": proposal_id}),
            )
            .await?,
    );
    let state = ops::cell(&v, &["state"]);
    let human = format!(
        "proposal {} · {} (project {})",
        format::clean(proposal_id),
        state,
        format::clean(&project_id)
    );
    Ok(Outcome::ok(
        "chat.dismiss_proposal",
        json!({
            "project_id": project_id,
            "proposal_id": proposal_id,
            "state": v.get("state").cloned().unwrap_or(Value::Null),
            "result": v,
        }),
        human,
    ))
}

#[cfg(test)]
mod tests {
    /// Only an approval that was not waiting before the message counts; the note names each
    /// one and says where to answer it.
    #[test]
    fn a_new_approval_ends_the_wait_for_the_reply() {
        let before = vec![json!({"id": "t1:r1", "tool": "Bash"})];
        let now = vec![
            json!({"id": "t1:r1", "tool": "Bash"}),
            json!({"id": "t2:r9", "tool": "Bash"}),
        ];
        let new = super::new_approvals(&before, now);
        assert_eq!(new, [json!({"id": "t2:r9", "tool": "Bash"})]);
        assert!(super::new_approvals(&before, before.clone()).is_empty());
        let text = super::waiting_human("default", &new);
        assert!(text.contains("t2:r9  Bash"), "{text}");
        assert!(text.contains("tamma unattended approvals answer"), "{text}");
        assert!(text.contains("tamma chat --history"), "{text}");
    }

    use super::*;

    fn stored(seq: u64, ty: &str, payload: Value) -> StoredEvent {
        serde_json::from_value(json!({
            "seq": seq.to_string(),
            "event_id": uuid_for(seq),
            "type": ty,
            "schema_version": 1,
            "recorded_at": format!("2026-12-09T20:0{seq}:00.000Z"),
            "correlation_id": uuid_for(seq),
            "tags": [],
            "payload": payload,
        }))
        .unwrap()
    }

    fn uuid_for(seq: u64) -> String {
        format!("00000000-0000-7000-8000-{seq:012}")
    }

    #[test]
    fn an_unanswered_chat_question_is_an_open_question() {
        let asked = |seq, project: &str| {
            stored(
                seq,
                "ORC.MESSAGE.APPENDED",
                json!({"projectId": project, "asks": true,
                "messageId": format!("m{seq}"), "text": "Before the run goes on, I need your call.\n1. Rate?"}),
            )
        };
        let note = |seq, project: &str| {
            stored(
                seq,
                "ORC.MESSAGE.APPENDED",
                json!({"projectId": project, "text": "Working on it."}),
            )
        };
        let reply = |seq, project: &str| {
            stored(
                seq,
                "ORC.MESSAGE.SUBMITTED",
                json!({"projectId": project, "text": "Use 1.085."}),
            )
        };
        // Asked, then a progress note: still open.
        let open = open_questions(&[asked(1, "p"), note(2, "p")]);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, "m1");
        assert_eq!(open[0].pill, "pending");
        assert_eq!(
            open[0].title,
            "Orchestrator asks in chat: Before the run goes on, I need your call."
        );
        // The person answered: closed. Another project's question stays open.
        let open = open_questions(&[asked(1, "p"), asked(2, "q"), reply(3, "p")]);
        assert_eq!(
            open.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["m2"]
        );
        // A message that waited since before the question is no answer to it.
        let mut early = reply(2, "p");
        early.payload["beforeQuestion"] = json!(true);
        assert_eq!(open_questions(&[asked(1, "p"), early]).len(), 1);
        // A note that is not a question opens nothing.
        assert!(open_questions(&[reply(1, "p"), note(2, "p")]).is_empty());
    }

    #[test]
    fn extract_proposal_reads_tool_results_and_top_level() {
        let chat = json!({
            "reply": "Ready to start.",
            "tool_results": [
                {"tool": "workflow.definitions", "status": "completed"},
                {
                    "tool": "workflow.start",
                    "status": "approval_required",
                    "proposal_id": "prop-42",
                    "flow_kind": "adl.issue-to-pr",
                    "flow_title": "Fix and merge",
                    "action_key": "platform-task:workflow.control"
                }
            ]
        });
        let (pid, details) = extract_proposal(&chat, "shop");
        assert_eq!(pid.as_deref(), Some("prop-42"));
        let details = details.unwrap();
        assert_eq!(details["proposal_id"], "prop-42");
        assert_eq!(details["project_id"], "shop");
        assert_eq!(details["flow_kind"], "adl.issue-to-pr");
        assert_eq!(details["flow_title"], "Fix and merge");

        let direct = json!({
            "reply": "Confirm start",
            "proposal_id": "prop-direct",
            "proposal": {"test_command": ["cargo", "test"]}
        });
        let (pid, details) = extract_proposal(&direct, "shop");
        assert_eq!(pid.as_deref(), Some("prop-direct"));
        assert_eq!(details.unwrap()["test_command"], json!(["cargo", "test"]));

        let none = json!({"reply": "Just chatting", "tool_results": []});
        assert_eq!(extract_proposal(&none, "shop"), (None, None));

        // Non-pending or dry-run tool_results carrying a proposal_id must be ignored.
        for ignored in [
            json!({
                "tool_results": [{
                    "tool": "workflow.start",
                    "status": "completed",
                    "proposal_id": "prop-done"
                }]
            }),
            json!({
                "tool_results": [{
                    "tool": "workflow.start",
                    "status": "failed",
                    "proposal_id": "prop-failed"
                }]
            }),
            json!({
                "tool_results": [{
                    "tool": "workflow.start",
                    "status": "approval_required",
                    "dry_run": true,
                    "proposal_id": "prop-dry"
                }]
            }),
        ] {
            assert_eq!(
                extract_proposal(&ignored, "shop"),
                (None, None),
                "{ignored}"
            );
        }
    }

    #[test]
    fn extract_workflow_id_handles_direct_tool_intake_and_ignores_dry_run_and_non_start_tools() {
        assert_eq!(
            extract_workflow_id(&json!({"workflow_id": "wf-repair"})).as_deref(),
            Some("wf-repair")
        );
        for tool in START_OR_RESUME_TOOLS {
            assert_eq!(
                extract_workflow_id(&json!({
                    "tool_results": [{
                        "tool": tool,
                        "status": "completed",
                        "result": {"workflow_id": "wf-started"}
                    }]
                }))
                .as_deref(),
                Some("wf-started"),
                "{tool}"
            );
        }
        // Read-only lookups, cancellations, questions, and switches must NOT populate workflow_id.
        for tool in [
            "workflow.status",
            "workflow.cancel",
            "workflow.ask_person",
            "provider.switch",
        ] {
            assert_eq!(
                extract_workflow_id(&json!({
                    "tool_results": [{
                        "tool": tool,
                        "status": "completed",
                        "result": {"workflow_id": "wf-other"}
                    }]
                })),
                None,
                "{tool}"
            );
        }
        // A completed workflow.status alongside a pending workflow.start proposal yields None.
        let mixed = json!({
            "tool_results": [
                {
                    "tool": "workflow.status",
                    "status": "completed",
                    "result": {"workflow_id": "wf-existing"}
                },
                {
                    "tool": "workflow.start",
                    "status": "approval_required",
                    "proposal_id": "prop-99"
                }
            ]
        });
        assert_eq!(extract_workflow_id(&mixed), None);
        assert_eq!(
            extract_proposal(&mixed, "shop").0.as_deref(),
            Some("prop-99")
        );

        assert_eq!(
            extract_workflow_id(&json!({
                "tool_results": [{
                    "tool": "workflow.start",
                    "status": "completed",
                    "dry_run": true,
                    "result": {"dry_run": true, "workflow_id": "wf-dry"}
                }]
            })),
            None
        );
        assert_eq!(
            extract_workflow_id(&json!({
                "intake": {"status": "completed", "result": {"workflow_id": "wf-intake"}}
            }))
            .as_deref(),
            Some("wf-intake")
        );
    }

    #[test]
    fn pick_project_handles_zero_one_and_multiple_projects() {
        assert_eq!(pick_project(&[], None).unwrap(), "default");
        assert_eq!(
            pick_project(&[("only-id", Some("repo".into()))], None).unwrap(),
            "only-id"
        );
        assert_eq!(
            pick_project(
                &[("p1", Some("alpha".into())), ("p2", Some("beta".into()))],
                Some("beta")
            )
            .unwrap(),
            "p2"
        );
        // Ambiguous multi-project invocations must fail even when one project has id `default`.
        assert!(pick_project(
            &[
                ("default", Some("alpha".into())),
                ("p2", Some("beta".into())),
            ],
            Some("other")
        )
        .is_err());
        assert!(pick_project(
            &[
                ("default", Some("alpha".into())),
                ("p2", Some("beta".into())),
            ],
            None
        )
        .is_err());
        assert!(pick_project(
            &[("p1", Some("alpha".into())), ("p2", Some("beta".into()))],
            Some("other")
        )
        .is_err());
    }

    #[test]
    fn read_bounded_utf8_reports_size_limit_even_across_multibyte_boundary() {
        // 5 copies of a 2-byte UTF-8 char = 10 bytes; with max_bytes = 5, take(6) splits a code
        // point if read into String directly, so reading bytes first must report the size limit.
        let payload = "é".repeat(5);
        let err = read_bounded_utf8(payload.as_bytes(), 5).unwrap_err();
        assert!(
            err.message.contains("exceeds 5 bytes"),
            "unexpected error: {}",
            err.message
        );
        assert_eq!(read_bounded_utf8(payload.as_bytes(), 10).unwrap(), payload);
        let invalid = read_bounded_utf8(&[0xff, 0xfe][..], 10).unwrap_err();
        assert!(
            invalid.message.contains("UTF-8"),
            "unexpected error: {}",
            invalid.message
        );
    }

    #[test]
    fn format_chat_human_includes_reply_proposal_hint_and_workflow() {
        let out = format_chat_human(
            "shop",
            "Ready to start working.",
            Some("prop-1"),
            Some(&json!({"flow_title": "Fix and merge"})),
            None,
        );
        assert!(out.contains("Ready to start working."), "{out}");
        assert!(out.contains("proposal_id: prop-1 (Fix and merge)"), "{out}");
        assert!(
            out.contains("tamma unattended approve-start --project shop --proposal prop-1"),
            "{out}"
        );

        let started = format_chat_human("shop", "Started!", None, None, Some("wf-99"));
        assert!(started.contains("Started!"), "{started}");
        assert!(started.contains("workflow_id: wf-99"), "{started}");
    }
}
