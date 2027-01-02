//! Epic D4 JSON-RPC methods: typed documents, workflows, the resident orchestrator, autonomy
//! governance, the Task View and schedules.
//!
//! Every call runs on a blocking thread against the daemon's single [`Workflows`] runtime,
//! which owns `TAMMA_HOME/workflows/workflows.sqlite`. Domain writes commit with their DCB
//! events in one transaction (a transactional outbox) and are drained into the event store by
//! [`tamma_workflows::store_sink`] using the outbox key as the store `command_id`, so a crash
//! between commit and append redelivers idempotently.
//!
//! | Method | Story |
//! |---|---|
//! | `document.register` / `validate` / `get` / `list` / `lineage` | D4-1 registry, validators, lineage |
//! | `workflow.start` / `status` / `list` / `resume` / `cancel` / `bookmarks` | D4-2/D4-3 lifecycle engine and ADL catalog |
//! | `workflow.shared.run` | Start a shared local flow (such as `project.repos.discover`) on a trigger the flow declares |
//! | `workflow.status_answer` | D15-26 Overview status: runs `status-answer` for a broad question and returns its sourced claims (never posts to the chat) |
//! | `workflow.timing` | Where a run's time went, from the event store (served by `run_timing.rs`, not here) |
//! | `orc.chat` / `steer_mirror` / `tools` / `status` | D4-4 resident orchestrator |
//! | `orc.agent.request` / `orc.agent.reply` | Agent channel: sub-agent help requests to their project's Tamma, bound to the caller's live turn |
//! | `orc.tool.<name>` | Tamma's built-in tools (issues, watchers, wake-ups): an agent's token binds the call to its own project; a person calls from Tamma Desktop |
//! | `governance.dial.get` / `dial.set` / `policy.check` | D4-5 autonomy dial and Action Catalog |
//! | `governance.design_budget.get` / `set` | The optional Juice budget: used and remaining this month; only the person sets it |
//! | `governance.tutorial.status` / `tutorial.levels` / `tutorial.complete` | The automation tutorial: nothing runs by itself until it is finished |
//! | `task.inbox` / `respond` | D4-5 revisioned Task View (first completion wins) |
//! | `schedule.create` / `list` / `pause` / `resume` / `run_now` / `history` / `trigger` | D4-6 schedule ledger |
//! | `repo.hygiene.status` / `run` / `proposal` / `keep` / `replaced` | The `repo-hygiene` check; only `proposal` names files, and only on this computer |
//! | `repo.commit_push.status` | One `git-commit-push` run: enums and counts only |
//! | `orc.tool.git.commit` / `orc.tool.git.push` | An agent's commit and push through `git-commit-push` (agent token only; the person approves) |
//! | `workflow.nested_changes` | Names of the nested repositories that hold back a finished run (Tamma Desktop only) |
//! | `requirements.list` / `get` / `resume` / `respond` / `route` / `cancel` | The requirements stage in front of work: ongoing runs, answers, restart, cancel (only the person answers) |
//! | `devruns.list` / `get` / `resume` / `respond` / `cancel` | Debugging and test-first coding runs behind implement stages: the hunt or the change, the waits, restart, cancel (only the person answers) |

use std::sync::Arc;

use serde_json::Value;
use tamma_core::ErrorCode;
use tamma_workflows::{WorkflowError, Workflows};

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;

/// Method prefixes served here.
pub(crate) const PREFIXES: &[&str] = &[
    "document.",
    "workflow.",
    "orc.",
    "governance.",
    "task.",
    "schedule.",
    "repo.hygiene.",
    "repo.commit_push.",
    "requirements.",
    "devruns.",
];

pub(crate) fn handles(method: &str) -> bool {
    PREFIXES.iter().any(|p| method.starts_with(p))
}

fn rpc_error(e: WorkflowError) -> RpcError {
    let err = RpcError::new(e.code, e.message);
    match e.data {
        Some(d) => err.with_data(d),
        None => err,
    }
}

pub(super) fn call(
    wf: &Workflows,
    principal: &str,
    method: &str,
    raw: Value,
) -> Result<Value, WorkflowError> {
    match method {
        "document.register" => wf.document_register(raw),
        "document.validate" => wf.document_validate(raw),
        "document.get" => wf.document_get(raw),
        "document.list" => wf.document_list(raw),
        "document.lineage" => wf.document_lineage(raw),
        "workflow.start" => wf.workflow_start(raw, principal),
        // A shared local flow (`flow_id`), started by a trigger the flow declares.
        "workflow.shared.run" => wf.shared_flow_start(raw, principal),
        "workflow.status" => wf.workflow_status(raw),
        "workflow.list" => wf.workflow_list(raw),
        "workflow.resume" => wf.workflow_resume(raw, principal),
        "workflow.cancel" => wf.workflow_cancel(raw, principal),
        "workflow.bookmarks" => wf.workflow_bookmarks(raw),
        "workflow.status_answer" => wf.workflow_status_answer(raw, principal),
        "orc.chat" => wf.orc_chat(raw, principal),
        "orc.queue.enqueue" => wf.orc_queue_enqueue(raw, principal, None, false),
        "orc.queue.list" => wf.orc_queue_list(raw),
        "orc.steer_mirror" => wf.orc_steer_mirror(raw),
        "orc.approve_start" => wf.orc_approve_start(raw, principal),
        "orc.dismiss_start" => wf.orc_dismiss_start(raw),
        "orc.tools" => wf.orc_tools(),
        "orc.status" => wf.orc_status(raw),
        "orc.peer.send" => wf.orc_peer_send(raw, principal),
        "orc.peer.wake" => wf.orc_peer_wake(raw),
        "orc.peer.reply" => wf.orc_peer_reply(raw, principal),
        "orc.peer.status" => wf.orc_peer_status(raw),
        "orc.peer.messages" => wf.orc_peer_messages(raw),
        "orc.peer.retry_offline" => wf.orc_peer_retry_offline(raw),
        "governance.dial.get" => wf.governance_dial_get(),
        "governance.dial.set" => wf.governance_dial_set(raw, principal),
        "governance.dial.request" => wf.governance_dial_request(raw, principal, false),
        "governance.action_override.list" => wf.governance_action_override_list(),
        "governance.action_override.set" => wf.governance_action_override_set(raw, principal),
        "governance.policy.check" => wf.governance_policy_check(raw),
        "governance.tutorial.status" => wf.governance_tutorial_status(),
        "governance.tutorial.levels" => wf.governance_tutorial_levels(),
        "governance.tutorial.complete" => wf.governance_tutorial_complete(raw, principal),
        // The secret scan's approved hosts and caller-info lists (H6): Desktop only, never an
        // agent, an MCP tool or a remote device.
        "governance.hosts.list" => wf.governance_hosts_list(raw),
        "governance.hosts.grant" => wf.governance_hosts_grant(raw, principal),
        "governance.hosts.revoke" => wf.governance_hosts_revoke(raw, principal),
        "governance.hosts.clear" => wf.governance_hosts_clear(raw, principal),
        // Package install proxy sites (TAM-174): Desktop only, never an agent, CLI, or remote device.
        "governance.install_hosts.list" => wf.governance_install_hosts_list(raw),
        "governance.install_hosts.add" => wf.governance_install_hosts_add(raw, principal),
        "governance.install_hosts.remove" => wf.governance_install_hosts_remove(raw, principal),
        "governance.memory.list" => wf.governance_memory_list(raw),
        "governance.memory.remove" => wf.governance_memory_remove(raw, principal),
        // The optional Juice budget (per project, per calendar month): anyone reads used and
        // remaining; only the person sets it (see `governance::required_action`).
        "governance.design_budget.get" => wf.design_budget_get(raw),
        "governance.design_budget.set" => wf.design_budget_set(raw, principal),
        "task.inbox" => wf.task_inbox(raw),
        "task.respond" => wf.task_respond(raw, principal),
        "schedule.create" => wf.schedule_create(raw, principal),
        "schedule.list" => wf.schedule_list(raw),
        "schedule.pause" => wf.schedule_pause(raw, principal),
        "schedule.resume" => wf.schedule_resume(raw, principal),
        "schedule.run_now" => wf.schedule_run_now(raw, principal),
        "schedule.history" => wf.schedule_history(raw),
        "schedule.trigger" => wf.schedule_trigger(raw),
        "repo.hygiene.status" => wf.repo_hygiene_status(raw),
        "repo.hygiene.run" => wf.repo_hygiene_run(raw, principal),
        // Local only: the one answer with file names (never on the remote allowlist).
        "repo.hygiene.proposal" => wf.repo_hygiene_proposal(raw),
        "repo.hygiene.keep" => wf.repo_hygiene_keep(raw),
        "repo.hygiene.replaced" => wf.repo_hygiene_replaced(raw, principal),
        "repo.commit_push.status" => wf.git_commit_push_status(raw),
        "requirements.list" => wf.requirements_list(raw),
        "requirements.get" => wf.requirements_get(raw),
        "requirements.resume" => wf.requirements_resume(raw),
        "requirements.respond" => wf.requirements_respond(raw, principal),
        "requirements.route" => wf.requirements_route(raw, principal),
        "requirements.cancel" => wf.requirements_cancel(raw, principal),
        "devruns.list" => wf.devruns_list(raw),
        "devruns.get" => wf.devruns_get(raw),
        "devruns.resume" => wf.devruns_resume(raw),
        "devruns.respond" => wf.devruns_respond(raw, principal),
        "devruns.cancel" => wf.devruns_cancel(raw, principal),
        "devruns.retry" => wf.devruns_retry(raw, principal),
        other => Err(WorkflowError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

fn thread_session(
    threads: Option<&tamma_threads::Threads>,
    token: &str,
) -> Result<tamma_threads::AgentSessionInfo, WorkflowError> {
    let refused = |msg: &str| WorkflowError::new(ErrorCode::InvalidRequest, msg.to_owned());
    threads
        .ok_or_else(|| refused("agent threads are unavailable"))?
        .agent_session_info(token)
        .map_err(|_| refused("invalid or expired agent token"))
}

fn check_session_binding(
    turn: &tamma_providers::turns::TurnIdentity,
    session: &tamma_threads::AgentSessionInfo,
) -> Result<(), WorkflowError> {
    if turn.sub_thread_id.as_deref() != Some(session.thread_id.as_str())
        || turn
            .project_id
            .as_deref()
            .filter(|p| !p.is_empty())
            .is_some_and(|p| p != session.project_id)
    {
        return Err(WorkflowError::new(
            ErrorCode::InvalidRequest,
            "agent token does not match the running turn",
        ));
    }
    Ok(())
}

/// `orc.agent.*` and `orc.tool.orc.ask*`: only a **running** provider turn or a live
/// agent-token attempt may ask, and only for itself. The workflow/thread, project and role
/// come from the daemon's own record of that turn or attempt; caller-supplied ids are
/// cross-checked, never trusted. Answers to a Needs-you question still go only through
/// `task.respond` (Desktop session gate).
fn agent_call(
    wf: &Workflows,
    turns: &tamma_providers::turns::ActiveTurnRegistry,
    threads: Option<&tamma_threads::Threads>,
    principal: &str,
    method: &str,
    mut raw: Value,
) -> Result<Value, WorkflowError> {
    let refused = |msg: &str| WorkflowError::new(ErrorCode::InvalidRequest, msg.to_owned());
    let turn_id = raw["turn_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let turn_token = raw["turn_token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let token = raw["agent_token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let session = if let Some(tid) = turn_id.as_deref() {
        let identity = match (turn_token.as_deref(), token.as_deref()) {
            (Some(ttok), Some(tok)) => {
                let id_by_turn = turns
                    .authenticate_running_turn(tid, ttok)
                    .ok_or_else(|| {
                        refused(
                            "only a running agent can ask its project's Tamma, and only for its own turn",
                        )
                    })?;
                // Both checks look up the same turn, so passing both binds the two tokens
                // to it.
                turns
                    .authenticate_running_agent(tid, tok)
                    .ok_or_else(|| refused("agent token does not match the running turn"))?;
                check_session_binding(&id_by_turn, &thread_session(threads, tok)?)?;
                id_by_turn
            }
            (Some(ttok), None) => turns.authenticate_running_turn(tid, ttok).ok_or_else(|| {
                refused(
                    "only a running agent can ask its project's Tamma, and only for its own turn",
                )
            })?,
            (None, Some(tok)) => {
                let id_by_agent = turns
                    .authenticate_running_agent(tid, tok)
                    .ok_or_else(|| refused("agent token does not match the running turn"))?;
                check_session_binding(&id_by_agent, &thread_session(threads, tok)?)?;
                id_by_agent
            }
            (None, None) => {
                return Err(refused(
                    "only a running agent can ask its project's Tamma, and only for its own turn",
                ));
            }
        };
        tamma_workflows::orc::agent::AgentSession::from(identity)
    } else if let Some(tok) = token.as_deref() {
        let info = thread_session(threads, tok)?;
        let bound_turn_id = format!("attempt:{}", info.attempt_id);
        let workflow_id = info
            .root_workflow_id
            .unwrap_or_else(|| info.thread_id.clone());
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("turn_id".into(), Value::String(bound_turn_id.clone()));
        }
        tamma_workflows::orc::agent::AgentSession {
            turn_id: bound_turn_id,
            workflow_id,
            project_id: Some(info.project_id),
            role: Some(info.role_id),
            thread_id: Some(info.thread_id),
        }
    } else {
        return Err(refused(
            "only a running agent can ask its project's Tamma, and only for its own turn",
        ));
    };
    if let Some(obj) = raw.as_object_mut() {
        obj.remove("agent_token");
        obj.remove("turn_token");
        if method == "orc.tool.orc.ask" {
            obj.entry("kind".to_owned())
                .or_insert_with(|| Value::String("help".into()));
            obj.entry("wants_reply".to_owned())
                .or_insert(Value::Bool(true));
        }
    }
    match method {
        "orc.agent.request" | "orc.tool.orc.ask" => wf.orc_agent_request(raw, principal, &session),
        "orc.agent.reply" | "orc.tool.orc.ask.reply" => wf.orc_agent_reply(raw, &session),
        other => Err(WorkflowError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

/// Who is calling a built-in tool. An agent is bound to its own project by its token (never
/// by a caller-supplied `project_id`); only a verified Tamma Desktop session may act as the
/// person, and only that session may confirm a call the automation level holds for review.
fn tool_caller(
    threads: Option<&tamma_threads::Threads>,
    desktop: bool,
    principal: &str,
    raw: &Value,
) -> Result<tamma_workflows::tools::ToolCaller, WorkflowError> {
    use tamma_workflows::tools::ToolCaller;
    let refused = |m: &str| WorkflowError::new(ErrorCode::InvalidRequest, m.to_owned());
    if let Some(token) = raw["agent_token"].as_str().filter(|t| !t.is_empty()) {
        let threads = threads.ok_or_else(|| refused("agent threads are unavailable"))?;
        let (thread_id, project_id) = threads
            .agent_identity(token)
            .map_err(|_| refused("invalid or expired agent token"))?;
        if let Some(claimed) = raw["project_id"].as_str() {
            if claimed != project_id {
                return Err(refused("agents can only use tools for their own project"));
            }
        }
        return Ok(ToolCaller::Agent {
            project_id,
            thread_id,
        });
    }
    if !desktop {
        return Err(refused(
            "Tamma's tools are available to agents (with their token) and to Tamma Desktop",
        ));
    }
    let project_id = raw["project_id"]
        .as_str()
        .filter(|p| !p.is_empty())
        .unwrap_or("default")
        .to_owned();
    Ok(ToolCaller::Person {
        project_id,
        principal: principal.to_owned(),
        confirmed: raw["confirmed"].as_bool() == Some(true),
    })
}

/// `orc.tool.git.commit` / `orc.tool.git.push`: an agent commits (and pushes) its own checkout
/// through the `git-commit-push` workflow. Only an agent's token may call them, the checkout
/// is the token's thread's, and the approval is the person's (`task.respond` needs Tamma
/// Desktop's session), so an agent never answers its own question. The answer has enums only,
/// plus the output of a commit or push that failed (a hook said no), as a developer would see
/// it in their terminal: it goes to this agent and nowhere else.
fn git_tool_call(
    wf: &Workflows,
    threads: Option<&tamma_threads::Threads>,
    method: &str,
    raw: &Value,
) -> Result<Value, WorkflowError> {
    let refused = |m: &str| WorkflowError::new(ErrorCode::InvalidRequest, m.to_owned());
    let token = raw["agent_token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| refused("Only an agent commits through this tool, with its token."))?;
    let threads = threads.ok_or_else(|| refused("agent threads are unavailable"))?;
    let (thread_id, project_id) = threads
        .agent_identity(token)
        .map_err(|_| refused("invalid or expired agent token"))?;
    if raw["project_id"]
        .as_str()
        .is_some_and(|claimed| claimed != project_id)
    {
        return Err(refused("agents can only use tools for their own project"));
    }
    let checkout = threads
        .agent_checkout(token)
        .map_err(|_| refused("invalid or expired agent token"))?
        .ok_or_else(|| refused("This agent is not working in a repository."))?;
    let push_only = method == "orc.tool.git.push";
    let mut start_params = serde_json::json!({
        "project_id": project_id,
        "repo_path": checkout.path.to_string_lossy(),
        "original_path": checkout.original.as_ref().map(|o| o.to_string_lossy().into_owned()),
        "hook_baseline": checkout.hook_baseline,
        "trigger": if push_only { "agent-push" } else { "agent-commit" },
        "source": "agent-tool",
        "message": raw["message"],
        "push": push_only || raw["push"].as_bool() == Some(true),
        "wait": true,
    });
    if !push_only {
        if let Some(paths) = raw.get("paths").filter(|v| !v.is_null()) {
            start_params["paths"] = paths.clone();
        }
    }
    let started = wf.git_commit_push_start(start_params, &format!("agent:{thread_id}"))?;
    let outcome = started["outcome"].as_str().unwrap_or("failed");
    let note = match outcome {
        "committed" => "Committed.",
        "pushed" => "Pushed.",
        "nothing-to-commit" => "Nothing to commit. Pass the checkout-relative file paths in `paths` (for example `paths: [\"src/lib.rs\"]`), or stage changes first if unsandboxed, then try again.",
        "blocked-secret" => "Stopped: a file whose name marks it as a secret is staged or in the commits to push, so nothing was committed or pushed. Remove it from `paths` (or unstage it), add it to .gitignore, and try again. Tamma never opens it.",
        "waiting-approval" => "Waiting for the person's OK in Tamma Desktop. Check later with tamma_workflow_status; you cannot answer it yourself.",
        "declined" => "The person said no. Nothing was committed or pushed.",
        "running" => "Still running. Check later with tamma_workflow_status.",
        _ => "It did not go through. Nothing secret was sent.",
    };
    let workflow_id = started["workflow_id"].as_str().unwrap_or_default();
    let output = wf.git_commit_push_take_output(workflow_id);
    let newer_files = wf.git_commit_push_take_newer_files(workflow_id);
    let note = match (&output, outcome, started["reason"].as_str()) {
        (Some(_), "failed", _) => "The commit or push failed; its output is below. Fix what it reports and try again.",
        (None, "failed", Some("unsafe-config")) => "Stopped: this checkout's git folder, or its own git settings, now name a program for git to run (an SSH command, credential helper, signing program, filter, include, hooks path, or another git folder) that wasn't there when your checkout was made. Nothing was committed or pushed. Undo that change, or ask the person.",
        (None, "failed", Some("already-staged")) => "Stopped: this checkout already has staged changes. Leave them alone and ask the person before committing with `paths`, so nothing they staged is swept in or lost.",
        (None, "failed", Some("invalid-paths")) => "Stopped: one or more entries in `paths` could not be staged (paths must be checkout-relative, inside your checkout, with no `..`, symlink escapes, `.git`, nested repositories, or ignored/missing files).",
        (None, "failed", Some("changed")) => "Stopped: the branch or files changed while the commit was being made, so the commit was taken back or left alone. Nothing was pushed.",
        (None, "failed", Some("detached")) => "HEAD is not on a branch. Check out a branch, then try again.",
        _ => note,
    };
    let newer_unknown = started["newer_working_files_unknown"].as_bool() == Some(true);
    let note = match (&newer_files, newer_unknown, outcome) {
        (Some(files), _, "committed" | "pushed") if !files.is_empty() => format!(
            "{note} Note: {} committed file(s) have newer unsaved-in-Git changes on disk: {}.",
            files.len(),
            files.join(", ")
        ),
        (_, true, "committed" | "pushed") => format!(
            "{note} Note: could not verify whether the committed files have newer unsaved-in-Git changes on disk; check git status."
        ),
        _ => note.to_owned(),
    };
    let mut answer = serde_json::json!({
        "tool": method.strip_prefix("orc.tool.").unwrap_or(method),
        "status": match outcome {
            "waiting-approval" => "needs_you",
            "declined" | "blocked-secret" => "denied",
            "failed" => "failed",
            _ => "completed",
        },
        "workflow_id": started["workflow_id"],
        "outcome": outcome,
        "push": started["push"],
        "steps": started["steps"],
        "reason": started["reason"],
        "note": note,
    });
    if let Some(output) = output {
        answer["output"] = Value::String(output);
    }
    if let Some(files) = newer_files.filter(|f| !f.is_empty()) {
        answer["newer_working_files"] = serde_json::json!(files);
    } else if newer_unknown {
        answer["newer_working_files_unknown"] = Value::Bool(true);
    }
    Ok(answer)
}

/// How the daemon looks up who a Juice tool call comes from: its own records, never the
/// caller's word.
struct DesignAuth<'a> {
    /// The live agent attempt a token belongs to.
    session: &'a dyn Fn(&str) -> Option<tamma_threads::AgentSessionInfo>,
    /// The running turn a turn id and its credential belong to.
    turn: &'a dyn Fn(&str, &str) -> Option<tamma_providers::turns::TurnIdentity>,
    /// Whether a role's configuration gives it the design tool.
    has_tool: &'a dyn Fn(&str) -> bool,
}

/// Who is calling a Juice tool, and what the daemon knows about them. An agent is bound to
/// its own project and role by its token; a workflow's design step by its running turn. Only
/// a verified Tamma Desktop session may act as the person.
fn design_caller(
    auth: &DesignAuth<'_>,
    desktop: bool,
    principal: &str,
    raw: &Value,
) -> Result<
    (
        tamma_workflows::tools::ToolCaller,
        tamma_workflows::design_tools::DesignAccess,
    ),
    WorkflowError,
> {
    use tamma_workflows::design_tools::DesignAccess;
    use tamma_workflows::tools::ToolCaller;
    let refused = |m: &str| WorkflowError::new(ErrorCode::InvalidRequest, m.to_owned());
    let text = |key: &str| {
        raw[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if let Some(token) = text("agent_token") {
        let info =
            (auth.session)(&token).ok_or_else(|| refused("invalid or expired agent token"))?;
        if info.project_id.is_empty() {
            return Err(refused("this agent is not working in a project"));
        }
        let access = DesignAccess {
            role_allowed: (auth.has_tool)(&info.role_id),
            workflow_id: info.root_workflow_id,
        };
        let caller = ToolCaller::Agent {
            project_id: info.project_id,
            thread_id: info.thread_id,
        };
        return Ok((caller, access));
    }
    if let (Some(turn_id), Some(turn_token)) = (text("turn_id"), text("turn_token")) {
        let turn = (auth.turn)(&turn_id, &turn_token)
            .ok_or_else(|| refused("only a running turn can use Juice, and only as itself"))?;
        let project_id = turn
            .project_id
            .filter(|p| !p.is_empty())
            .ok_or_else(|| refused("this turn is not working in a project"))?;
        let access = DesignAccess {
            role_allowed: turn.role.as_deref().is_some_and(auth.has_tool),
            workflow_id: Some(turn.workflow_id),
        };
        let caller = ToolCaller::Agent {
            project_id,
            thread_id: turn.sub_thread_id.unwrap_or(turn.turn_id),
        };
        return Ok((caller, access));
    }
    if !desktop {
        return Err(refused(
            "Juice is available to the designer (with its own credential) and to Tamma Desktop",
        ));
    }
    let caller = ToolCaller::Person {
        project_id: text("project_id").unwrap_or_else(|| "default".to_owned()),
        principal: principal.to_owned(),
        confirmed: raw["confirmed"].as_bool() == Some(true),
    };
    Ok((caller, DesignAccess::default()))
}

/// `orc.tool.juice.<operation>`: one of the designer's Juice tools, through the role check
/// and the project's governance gate.
fn design_call(
    wf: &Workflows,
    turns: &tamma_providers::turns::ActiveTurnRegistry,
    threads: Option<&tamma_threads::Threads>,
    desktop: bool,
    principal: &str,
    method: &str,
    raw: Value,
) -> Result<Value, WorkflowError> {
    let auth = DesignAuth {
        session: &|token| threads.and_then(|t| t.agent_session_info(token).ok()),
        turn: &|turn_id, turn_token| turns.authenticate_running_turn(turn_id, turn_token),
        has_tool: &|role| {
            threads
                .is_some_and(|t| t.role_allows_tool(role, tamma_workflows::design_tools::ROLE_TOOL))
        },
    };
    let (caller, access) = design_caller(&auth, desktop, principal, &raw)?;
    let name = method.strip_prefix("orc.tool.").unwrap_or(method);
    let mut args = raw;
    if let Some(o) = args.as_object_mut() {
        for k in [
            "agent_token",
            "turn_id",
            "turn_token",
            "project_id",
            "confirmed",
        ] {
            o.remove(k);
        }
    }
    wf.design_tool_call(&caller, &access, name, args)
}

/// `orc.tool.<name>`: one built-in tool call through the project's governance gate.
fn tool_call(
    wf: &Workflows,
    threads: Option<&tamma_threads::Threads>,
    desktop: bool,
    principal: &str,
    method: &str,
    raw: Value,
) -> Result<Value, WorkflowError> {
    if matches!(method, "orc.tool.git.commit" | "orc.tool.git.push") {
        return git_tool_call(wf, threads, method, &raw);
    }
    let name = method.strip_prefix("orc.tool.").unwrap_or(method);
    let caller = tool_caller(threads, desktop, principal, &raw)?;
    let mut args = raw;
    if let Some(o) = args.as_object_mut() {
        for k in ["agent_token", "project_id", "confirmed"] {
            o.remove(k);
        }
    }
    wf.builtin_tool_call(&caller, name, args)
}

fn strip_agent_requirements_details(status: &mut Value) {
    if let Some(req) = status
        .get_mut("requirements")
        .and_then(Value::as_object_mut)
    {
        req.remove("document");
        req.remove("wait");
    }
}

/// Serves `workflow.status`, enforcing strict project isolation and stripping private
/// requirements draft/wait payloads for agent callers. Non-agent local UI/CLI callers receive
/// the full status (including pending requirements drafts).
fn workflow_status_call(
    wf: &Workflows,
    turns: &tamma_providers::turns::ActiveTurnRegistry,
    threads: Option<&tamma_threads::Threads>,
    is_agent: bool,
    raw: Value,
) -> Result<Value, RpcError> {
    workflow_status_call_with(
        wf,
        &|tok| thread_session(threads, tok),
        &|tid, ttok| turns.authenticate_running_turn(tid, ttok),
        is_agent,
        raw,
    )
}

fn workflow_status_call_with(
    wf: &Workflows,
    session: &dyn Fn(&str) -> Result<tamma_threads::AgentSessionInfo, WorkflowError>,
    turn: &dyn Fn(&str, &str) -> Option<tamma_providers::turns::TurnIdentity>,
    is_agent: bool,
    mut raw: Value,
) -> Result<Value, RpcError> {
    let raw_agent_token = raw.get("agent_token").cloned();
    let raw_turn_id = raw.get("turn_id").cloned();
    let raw_turn_token = raw.get("turn_token").cloned();
    let has_token_param = raw_agent_token.as_ref().is_some_and(|v| !v.is_null())
        || raw_turn_token.as_ref().is_some_and(|v| !v.is_null());
    if !is_agent && !has_token_param {
        return wf.workflow_status(raw).map_err(rpc_error);
    }

    let agent_token = raw_agent_token
        .as_ref()
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let turn_id = raw_turn_id
        .as_ref()
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let turn_token = raw_turn_token
        .as_ref()
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    let caller_project = if let Some(tok) = agent_token {
        let info = session(tok).map_err(rpc_error)?;
        if let (Some(tid), Some(ttok)) = (turn_id, turn_token) {
            let identity = turn(tid, ttok).ok_or_else(|| {
                RpcError::new(
                    ErrorCode::InvalidRequest,
                    "invalid or expired turn credential",
                )
            })?;
            check_session_binding(&identity, &info).map_err(rpc_error)?;
        }
        info.project_id
    } else if let (Some(tid), Some(ttok)) = (turn_id, turn_token) {
        let identity = turn(tid, ttok).ok_or_else(|| {
            RpcError::new(
                ErrorCode::InvalidRequest,
                "invalid or expired turn credential",
            )
        })?;
        identity
            .project_id
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::InvalidRequest,
                    "turn credential is not bound to a project",
                )
            })?
    } else {
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            "agent sessions must present a valid agent_token to read workflow status",
        )
        .with_data(serde_json::json!({"code": super::governance::CODE_AGENT_FORBIDDEN})));
    };

    if let Some(obj) = raw.as_object_mut() {
        for k in ["agent_token", "turn_id", "turn_token"] {
            obj.remove(k);
        }
    }
    let workflow_id = raw
        .get("workflow_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !workflow_id.is_empty() {
        match wf.workflow_project_id(&workflow_id) {
            Ok(owner) if owner != caller_project => {
                // Indistinguishable NotFound (matches `load_workflow` and `ipc/threads.rs`) so
                // cross-project agents cannot enumerate workflow IDs in other projects.
                return Err(rpc_error(WorkflowError::not_found(format!(
                    "workflow {workflow_id} not found"
                ))));
            }
            Ok(_) => {}
            Err(e) => return Err(rpc_error(e)),
        }
    }
    let mut status = wf.workflow_status(raw).map_err(rpc_error)?;
    strip_agent_requirements_details(&mut status);
    Ok(status)
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let wf = state.workflows.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "workflows are unavailable: workflow state failed to open at daemon start",
        )
    })?;
    let method = method.to_owned();
    let principal = peer.principal.as_str().to_owned();
    let desktop_connected = state
        .desktop_sessions
        .load(std::sync::atomic::Ordering::SeqCst)
        > 0;
    let raw = raw.unwrap_or(Value::Null);
    let desktop = peer.user_session == super::UserSessionKind::DesktopCapability;
    let is_agent = super::governance::peer_is_agent(state, peer).await;
    // Local details that no event, agent, model or other device gets.
    let local_only = match method.as_str() {
        "orc.start_proposal" => Some("a start proposal's commands and folder"),
        "workflow.nested_changes" => Some("which nested repositories hold back a run"),
        _ => None,
    };
    if let Some(what) = local_only {
        if is_agent {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                format!("agent sessions cannot see {what}"),
            )
            .with_data(serde_json::json!({"code": super::governance::CODE_AGENT_FORBIDDEN})));
        }
        if !desktop {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                format!("only Tamma Desktop can see {what}"),
            )
            .with_data(
                serde_json::json!({"code": super::governance::CODE_USER_SESSION_REQUIRED}),
            ));
        }
        return tokio::task::spawn_blocking(move || {
            match method.as_str() {
                "orc.start_proposal" => wf.orc_start_proposal(raw),
                _ => wf.workflow_nested_changes(raw),
            }
            .map_err(rpc_error)
        })
        .await
        .map_err(|_| RpcError::new(ErrorCode::Internal, "workflow task failed"))?;
    }
    // Who may speak as the person in the project chat: Tamma Desktop's session, or in a folder
    // started unattended, the plain local client that stands in for them (the benchmark kit,
    // never an agent), the same client `unattended_answer_allowed` lets answer cards and press
    // Start. Only then does a chat message count as the person's own words (`person: true`).
    let chat_person = desktop
        || ((method == "orc.chat" || method.starts_with("orc.queue."))
            && state.unattended_origin
            && peer.principal.as_str().starts_with("local-uid:")
            && !is_agent);
    let threads = state.threads.clone();
    let turns = state.turns.clone();
    let providers = state.providers.clone();
    match tokio::task::spawn_blocking(move || {
        if method == "workflow.status" {
            return workflow_status_call(&wf, &turns, threads.as_deref(), is_agent, raw);
        }
        if method.starts_with("orc.agent.")
            || matches!(
                method.as_str(),
                "orc.tool.orc.ask" | "orc.tool.orc.ask.reply"
            )
        {
            return agent_call(&wf, &turns, threads.as_deref(), &principal, &method, raw)
                .map_err(rpc_error);
        }
        if method.starts_with("orc.tool.juice.") {
            return design_call(
                &wf,
                &turns,
                threads.as_deref(),
                desktop,
                &principal,
                &method,
                raw,
            )
            .map_err(rpc_error);
        }
        if method.starts_with("orc.tool.") {
            return tool_call(&wf, threads.as_deref(), desktop, &principal, &method, raw)
                .map_err(rpc_error);
        }
        if method == "task.respond" {
            // Without Desktop's session (the benchmark kit) only some kinds may be answered:
            // decided inside the answer's transaction, never by an earlier read.
            return wf
                .task_respond_from(raw, &principal, desktop)
                .map_err(rpc_error);
        }
        if method == "task.inbox" && desktop {
            // Only Tamma Desktop on this computer sees the names on a hooks question.
            return wf.task_inbox_local(raw).map_err(rpc_error);
        }
        if method == "governance.dial.request" {
            return wf
                .governance_dial_request(raw, &principal, desktop_connected)
                .map_err(rpc_error);
        }
        // The person's queued words: only they change them, by the same rule as for sending.
        match method.as_str() {
            "orc.queue.edit" => return wf.orc_queue_edit(raw, chat_person).map_err(rpc_error),
            "orc.queue.remove" => {
                return wf.orc_queue_remove(raw, chat_person).map_err(rpc_error);
            }
            "orc.queue.resume" => {
                return wf.orc_queue_resume(raw, chat_person).map_err(rpc_error);
            }
            "orc.queue.send_again" => {
                return wf.orc_queue_send_again(raw, chat_person).map_err(rpc_error);
            }
            _ => {}
        }
        let mut raw = raw;
        if let Some(threads) = threads {
            let project = raw["project_id"].as_str().unwrap_or("default");
            if method == "orc.chat" {
                let root = threads
                    .ensure_project_root(project, &principal)
                    .map_err(|e| RpcError::new(e.code, e.message))?;
                return wf
                    .orc_project_chat_from(raw, &principal, root, chat_person)
                    .map_err(rpc_error);
            } else if method == "orc.queue.enqueue" {
                // Stored with what `orc.chat` takes from the session, for the turn that reads it.
                let root = threads
                    .ensure_project_root(project, &principal)
                    .map_err(|e| RpcError::new(e.code, e.message))?;
                return wf
                    .orc_queue_enqueue(raw, &principal, root, chat_person)
                    .map_err(rpc_error);
            } else if matches!(
                method.as_str(),
                "workflow.start" | "repo.hygiene.run" | "repo.hygiene.replaced"
            ) && raw["repo_path"].is_null()
            {
                if let Some(path) = threads
                    .project_path(project)
                    .map_err(|e| RpcError::new(e.code, e.message))?
                {
                    raw["repo_path"] = path.into();
                }
            }
        }
        let project_for_refresh = raw["project_id"].as_str().map(str::to_owned);
        let prev_dial = (method == "governance.dial.set").then(|| wf.effective_dial());
        let res = call(&wf, &principal, &method, raw).map_err(rpc_error)?;
        match method.as_str() {
            "governance.dial.set" => {
                let new_dial = wf.effective_dial();
                if let (Some(hub), Some(prev)) = (providers.as_ref(), prev_dial) {
                    hub.cancel_turns_below_dial(prev, new_dial);
                }
                turns.apply_dial_change(new_dial);
            }
            "governance.hosts.revoke" | "governance.hosts.clear" => {
                let net = wf.net_hosts_for(project_for_refresh.as_deref().unwrap_or(""));
                turns.refresh_net_hosts(project_for_refresh.as_deref(), net);
            }
            _ => {}
        }
        Ok(res)
    })
    .await
    {
        Ok(r) => r,
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "workflow task failed")),
    }
}

#[cfg(test)]
mod tool_gate_tests {
    use super::*;
    use serde_json::json;
    use tamma_workflows::tools::ToolCaller;

    #[test]
    fn only_desktop_or_an_agent_token_may_call_built_in_tools() {
        let e = tool_caller(None, false, "local:cli", &json!({"project_id": "p1"})).unwrap_err();
        assert!(e.message.contains("Tamma Desktop"), "{}", e.message);
        // A token without the thread runtime cannot be resolved, so it is refused.
        let e = tool_caller(None, true, "local:desktop", &json!({"agent_token": "t"})).unwrap_err();
        assert!(e.message.contains("unavailable"), "{}", e.message);
        match tool_caller(
            None,
            true,
            "local:desktop",
            &json!({"project_id": "p1", "confirmed": true}),
        )
        .unwrap()
        {
            ToolCaller::Person {
                project_id,
                confirmed,
                ..
            } => {
                assert_eq!(project_id, "p1");
                assert!(confirmed);
            }
            other => panic!("unexpected caller {other:?}"),
        }
    }

    #[test]
    fn confirming_a_tool_call_needs_a_desktop_session() {
        assert!(super::super::governance::required_action(
            "orc.tool.issue.update",
            Some(&json!({"confirmed": true}))
        )
        .is_some());
        assert!(super::super::governance::required_action(
            "orc.tool.issue.update",
            Some(&json!({}))
        )
        .is_none());
    }
    #[test]
    fn unavailable_or_expired_agent_sessions_leave_project_work_and_tool_requests_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let cfg = crate::DaemonConfig::new(root);
        let wf = Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap();
        let threads =
            tamma_threads::Threads::open(cfg.threads, tamma_threads::null_sink()).unwrap();
        let turns =
            tamma_providers::turns::ActiveTurnRegistry::new(tamma_providers::events::null_sink());
        for (service, why) in [
            (None, "agent threads are unavailable"),
            (Some(&threads), "invalid or expired agent token"),
        ] {
            let params = json!({"agent_token":"expired"});
            for error in [
                agent_call(
                    &wf,
                    &turns,
                    service,
                    "fixture",
                    "orc.agent.request",
                    params.clone(),
                )
                .unwrap_err(),
                git_tool_call(&wf, service, "orc.tool.git.commit", &params).unwrap_err(),
                tool_caller(service, true, "fixture", &params).unwrap_err(),
            ] {
                assert_eq!(error.code, ErrorCode::InvalidRequest);
                assert_eq!(error.message, why);
            }
        }
        for creds in [
            json!({"turn_token":"expired"}),
            json!({"turn_token":"expired","agent_token":"expired"}),
            json!({"agent_token":"expired"}),
        ] {
            let mut args = creds;
            args["turn_id"] = json!("never-started");
            let err = agent_call(
                &wf,
                &turns,
                Some(&threads),
                "fixture",
                "orc.agent.request",
                args,
            )
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidRequest);
        }
        assert_eq!(wf.running_workflow_count().unwrap(), 0);
        assert_eq!(threads.running_attempts().unwrap(), 0);
    }

    #[test]
    fn a_running_turn_inherits_only_its_own_threads_session() {
        let mut turn = tamma_providers::turns::TurnIdentity {
            turn_id: "turn".into(),
            workflow_id: "run".into(),
            project_id: None,
            role: None,
            sub_thread_id: Some("child".into()),
            agent_token_hash: None,
        };
        let session = tamma_threads::AgentSessionInfo {
            thread_id: "child".into(),
            attempt_id: "attempt".into(),
            project_id: "billing".into(),
            role_id: "developer".into(),
            root_workflow_id: Some("run".into()),
            provider_instance_id: None,
            model_id: None,
        };
        for project in [None, Some(""), Some("billing")] {
            turn.project_id = project.map(str::to_owned);
            check_session_binding(&turn, &session).unwrap();
        }
        turn.project_id = Some("shipping".into());
        assert_eq!(
            check_session_binding(&turn, &session).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        turn.project_id = Some("billing".into());
        turn.sub_thread_id = Some("another-child".into());
        assert_eq!(
            check_session_binding(&turn, &session).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }
}

#[cfg(test)]
mod design_caller_tests {
    use super::*;
    use serde_json::json;
    use tamma_providers::turns::TurnIdentity;
    use tamma_threads::AgentSessionInfo;
    use tamma_workflows::tools::ToolCaller;

    fn session(token: &str) -> Option<AgentSessionInfo> {
        let (role, project, workflow) = match token {
            "designer" => ("ux-designer", "proj-a", Some("wf-1")),
            "reviewer" => ("reviewer", "proj-a", None),
            "homeless" => ("ux-designer", "", None),
            _ => return None,
        };
        Some(AgentSessionInfo {
            thread_id: format!("th-{token}"),
            attempt_id: "att-1".into(),
            project_id: project.into(),
            role_id: role.into(),
            root_workflow_id: workflow.map(str::to_owned),
            provider_instance_id: None,
            model_id: None,
        })
    }

    fn turn(turn_id: &str, turn_token: &str) -> Option<TurnIdentity> {
        if turn_token != "live" {
            return None;
        }
        let (role, project, thread) = match turn_id {
            "turn-design" => (Some("ux_designer"), Some("proj-a"), None),
            "turn-plan" => (Some("planner"), Some("proj-a"), Some("sub-1")),
            "turn-roleless" => (None, Some("proj-a"), None),
            "turn-homeless" => (Some("ux_designer"), Some(""), None),
            "turn-no-project" => (Some("ux_designer"), None, None),
            _ => return None,
        };
        Some(TurnIdentity {
            turn_id: turn_id.into(),
            workflow_id: "wf-9".into(),
            project_id: project.map(str::to_owned),
            role: role.map(str::to_owned),
            sub_thread_id: thread.map(str::to_owned),
            agent_token_hash: None,
        })
    }

    fn has_tool(role: &str) -> bool {
        matches!(role, "ux-designer" | "ux_designer")
    }

    fn resolve(
        desktop: bool,
        raw: Value,
    ) -> Result<(ToolCaller, tamma_workflows::design_tools::DesignAccess), WorkflowError> {
        let auth = DesignAuth {
            session: &session,
            turn: &turn,
            has_tool: &has_tool,
        };
        design_caller(&auth, desktop, "local:test", &raw)
    }

    #[test]
    fn an_agent_is_its_tokens_project_thread_and_role() {
        let (caller, access) = resolve(false, json!({"agent_token": "designer"})).unwrap();
        assert_eq!(
            caller,
            ToolCaller::Agent {
                project_id: "proj-a".into(),
                thread_id: "th-designer".into()
            }
        );
        assert!(access.role_allowed);
        assert_eq!(access.workflow_id.as_deref(), Some("wf-1"));

        // Another role's agent is recognised and has no design tool.
        let (_, access) = resolve(false, json!({"agent_token": "reviewer"})).unwrap();
        assert!(!access.role_allowed);
        assert_eq!(access.workflow_id, None);

        // What the caller says about itself changes nothing, even from Desktop.
        let claims = json!({
            "agent_token": "reviewer", "project_id": "proj-b", "confirmed": true,
            "role": "ux-designer", "turn_id": "turn-design", "turn_token": "live",
        });
        let (caller, access) = resolve(true, claims).unwrap();
        assert_eq!(caller.project_id(), "proj-a");
        assert!(matches!(caller, ToolCaller::Agent { .. }));
        assert!(!access.role_allowed);

        for (token, message) in [
            ("forged", "invalid or expired"),
            ("homeless", "not working in a project"),
        ] {
            let error = resolve(true, json!({"agent_token": token})).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest);
            assert!(error.message.contains(message), "{}", error.message);
        }
    }

    #[test]
    fn a_workflow_step_is_its_running_turns_project_and_role() {
        let (caller, access) = resolve(
            false,
            json!({"turn_id": "turn-design", "turn_token": "live"}),
        )
        .unwrap();
        assert_eq!(
            caller,
            ToolCaller::Agent {
                project_id: "proj-a".into(),
                thread_id: "turn-design".into()
            }
        );
        assert!(access.role_allowed);
        assert_eq!(access.workflow_id.as_deref(), Some("wf-9"));

        let (caller, access) =
            resolve(false, json!({"turn_id": "turn-plan", "turn_token": "live"})).unwrap();
        assert!(matches!(caller, ToolCaller::Agent { thread_id, .. } if thread_id == "sub-1"));
        assert!(!access.role_allowed, "the planner has no design tool");
        let (_, access) = resolve(
            false,
            json!({"turn_id": "turn-roleless", "turn_token": "live"}),
        )
        .unwrap();
        assert!(
            !access.role_allowed,
            "a turn without a role has no design tool"
        );

        for (raw, message) in [
            (
                json!({"turn_id": "turn-design", "turn_token": "stale"}),
                "only a running turn",
            ),
            (
                json!({"turn_id": "turn-gone", "turn_token": "live"}),
                "only a running turn",
            ),
            (
                json!({"turn_id": "turn-homeless", "turn_token": "live"}),
                "not working in a project",
            ),
            (
                json!({"turn_id": "turn-no-project", "turn_token": "live"}),
                "not working in a project",
            ),
        ] {
            let error = resolve(true, raw).unwrap_err();
            assert!(error.message.contains(message), "{}", error.message);
        }
        // Half a turn credential is no credential.
        for raw in [
            json!({"turn_id": "turn-design"}),
            json!({"turn_token": "live"}),
            json!({"turn_id": " ", "turn_token": "live"}),
        ] {
            let error = resolve(false, raw).unwrap_err();
            assert!(error.message.contains("Tamma Desktop"), "{}", error.message);
        }
    }

    #[test]
    fn only_tamma_desktop_may_act_as_the_person() {
        let error = resolve(false, json!({"project_id": "proj-a", "confirmed": true})).unwrap_err();
        assert!(error.message.contains("Tamma Desktop"), "{}", error.message);
        let (caller, access) =
            resolve(true, json!({"project_id": "proj-a", "confirmed": true})).unwrap();
        assert_eq!(
            caller,
            ToolCaller::Person {
                project_id: "proj-a".into(),
                principal: "local:test".into(),
                confirmed: true
            }
        );
        assert_eq!(
            access,
            tamma_workflows::design_tools::DesignAccess::default()
        );
        let (caller, _) = resolve(true, json!({"confirmed": "yes"})).unwrap();
        assert_eq!(
            caller,
            ToolCaller::Person {
                project_id: "default".into(),
                principal: "local:test".into(),
                confirmed: false
            }
        );
        // Confirming, and every sign-in method, needs the Desktop session.
        use super::super::governance::required_action;
        assert!(required_action(
            "orc.tool.juice.delete_generation",
            Some(&json!({"confirmed": true}))
        )
        .is_some());
        assert!(required_action(
            "orc.tool.juice.delete_generation",
            Some(&json!({"id": "gen_1"}))
        )
        .is_none());
        for method in tamma_connectors::METHODS
            .iter()
            .filter(|m| m.starts_with("connector.juice."))
        {
            assert_eq!(
                required_action(method, None),
                Some("manage the Juice sign-in"),
                "{method}"
            );
        }
    }
}

#[cfg(test)]
mod workflow_status_security_tests {
    use super::*;
    use serde_json::json;
    use tamma_providers::turns::TurnIdentity;
    use tamma_threads::AgentSessionInfo;
    use tamma_workflows::WorkflowsConfig;

    fn fake_session(tok: &str) -> Result<AgentSessionInfo, WorkflowError> {
        let project = match tok {
            "tok-a" => "proj-a",
            "tok-b" => "proj-b",
            _ => {
                return Err(WorkflowError::new(
                    ErrorCode::InvalidRequest,
                    "invalid or expired agent token",
                ))
            }
        };
        Ok(AgentSessionInfo {
            thread_id: format!("th-{project}"),
            attempt_id: format!("att-{project}"),
            project_id: project.into(),
            role_id: "developer".into(),
            root_workflow_id: None,
            provider_instance_id: None,
            model_id: None,
        })
    }

    fn fake_turn(tid: &str, ttok: &str) -> Option<TurnIdentity> {
        if ttok != "live" {
            return None;
        }
        let project = match tid {
            "turn-a" => "proj-a",
            "turn-b" => "proj-b",
            _ => return None,
        };
        Some(TurnIdentity {
            turn_id: tid.into(),
            workflow_id: format!("wf-{project}"),
            project_id: Some(project.into()),
            role: Some("developer".into()),
            sub_thread_id: Some(format!("th-{project}")),
            agent_token_hash: None,
        })
    }

    #[test]
    fn workflow_status_enforces_agent_project_scope_and_strips_requirements_draft() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = WorkflowsConfig::new(
            dir.path().to_path_buf(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        cfg.requirements.gate_work = false;
        let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
        let started = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "project_id": "proj-a",
                    "title": "Secret proj-a work",
                    "dry_run": true,
                }),
                "local:test",
            )
            .unwrap();
        let wf_id = started["workflow_id"].as_str().unwrap().to_owned();

        // Seed an active requirements run with a pending draft & wait for proj-a.
        let db = rusqlite::Connection::open(dir.path().join("workflows.sqlite")).unwrap();
        db.execute(
            "INSERT INTO requirements_runs (
                run_id, workflow_id, engine, work_workflow_id, project_id, thread_id,
                wire_thread_id, origin, status, phase, stage, step_seq, waiting_for,
                wait, round, max_rounds, started_at_ms, updated_at_ms
             ) VALUES (
                'req-sec-1', 'adl.requirements', 'local', ?1, 'proj-a', 'orc:proj-a',
                't-sec', 'chat', 'active', 'human', 'approve', 1, 'human',
                ?2, 0, 1, 1000, 1000
             )",
            rusqlite::params![
                &wf_id,
                json!({
                    "wait_id": "wait-approve-1",
                    "stage_id": "approve",
                    "kind": "plan_decision",
                    "question": "Approve confidential requirements?",
                    "options": [{"id": "approve", "label": "Approve"}],
                    "questions": [],
                })
                .to_string(),
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO requirements_data (run_id, request, document) VALUES ('req-sec-1', 'req', ?1)",
            ["# Confidential proj-a requirements draft\n- AC-1: secret spec"],
        )
        .unwrap();

        // 1. Local non-agent UI/CLI caller sees the full pending draft and wait.
        let ui_view = workflow_status_call_with(
            &wf,
            &fake_session,
            &fake_turn,
            false,
            json!({"workflow_id": wf_id}),
        )
        .unwrap();
        assert_eq!(ui_view["requirements"]["document_state"], "draft");
        assert!(ui_view["requirements"]["document"]
            .as_str()
            .unwrap()
            .contains("Confidential proj-a requirements draft"));
        assert!(ui_view["requirements"]["wait"].is_object());

        // 2. Same-project agent (agent_token or turn_token) sees metadata, with document & wait stripped.
        for req in [
            json!({"workflow_id": wf_id, "agent_token": "tok-a"}),
            json!({"workflow_id": wf_id, "turn_id": "turn-a", "turn_token": "live"}),
        ] {
            let agent_a =
                workflow_status_call_with(&wf, &fake_session, &fake_turn, true, req).unwrap();
            assert_eq!(agent_a["workflow_id"], wf_id);
            assert_eq!(agent_a["requirements"]["document_state"], "draft");
            assert!(
                agent_a["requirements"].get("document").is_none(),
                "{agent_a}"
            );
            assert!(agent_a["requirements"].get("wait").is_none(), "{agent_a}");
            assert!(!agent_a.to_string().contains("Confidential proj-a"));
        }

        // 3. Cross-project agent (agent_token or turn_token) gets indistinguishable NotFound.
        let missing_err = workflow_status_call_with(
            &wf,
            &fake_session,
            &fake_turn,
            true,
            json!({"workflow_id": "wf-does-not-exist", "agent_token": "tok-b"}),
        )
        .unwrap_err();
        assert_eq!(missing_err.kind(), Some(ErrorCode::NotFound));
        for req in [
            json!({"workflow_id": wf_id, "agent_token": "tok-b"}),
            json!({"workflow_id": wf_id, "turn_id": "turn-b", "turn_token": "live"}),
        ] {
            let cross_err =
                workflow_status_call_with(&wf, &fake_session, &fake_turn, true, req).unwrap_err();
            assert_eq!(cross_err.kind(), Some(ErrorCode::NotFound));
            assert_eq!(cross_err.message, format!("workflow {wf_id} not found"));
        }

        // 4. Tokenless agent peer is refused with CODE_AGENT_FORBIDDEN.
        let no_token_err = workflow_status_call_with(
            &wf,
            &fake_session,
            &fake_turn,
            true,
            json!({"workflow_id": wf_id}),
        )
        .unwrap_err();
        assert_eq!(no_token_err.kind(), Some(ErrorCode::InvalidRequest));
        assert_eq!(
            no_token_err.data.as_ref().and_then(|d| d["code"].as_str()),
            Some(super::super::governance::CODE_AGENT_FORBIDDEN)
        );
    }
}
