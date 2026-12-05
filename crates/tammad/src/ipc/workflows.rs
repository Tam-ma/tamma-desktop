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
//! | `orc.chat` / `steer_mirror` / `tools` / `status` | D4-4 resident orchestrator |
//! | `orc.agent.request` / `orc.agent.reply` | Agent channel: sub-agent help requests to their project's Tamma, bound to the caller's live turn |
//! | `orc.tool.<name>` | Tamma's built-in tools (issues, watchers, wake-ups): an agent's token binds the call to its own project; a person calls from Tamma Desktop |
//! | `governance.dial.get` / `dial.set` / `policy.check` | D4-5 autonomy dial and Action Catalog |
//! | `governance.tutorial.status` / `tutorial.levels` / `tutorial.complete` | The automation tutorial: nothing runs by itself until it is finished |
//! | `task.inbox` / `respond` | D4-5 revisioned Task View (first completion wins) |
//! | `schedule.create` / `list` / `pause` / `resume` / `run_now` / `history` / `trigger` | D4-6 schedule ledger |
//! | `repo.hygiene.status` / `run` / `proposal` / `keep` / `replaced` | The `repo-hygiene` check; only `proposal` names files, and only on this computer |
//! | `repo.commit_push.status` | One `git-commit-push` run: enums and counts only |
//! | `orc.tool.git.commit` / `orc.tool.git.push` | An agent's commit and push through `git-commit-push` (agent token only; the person approves) |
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
        "workflow.status" => wf.workflow_status(raw),
        "workflow.list" => wf.workflow_list(raw),
        "workflow.resume" => wf.workflow_resume(raw, principal),
        "workflow.cancel" => wf.workflow_cancel(raw, principal),
        "workflow.bookmarks" => wf.workflow_bookmarks(raw),
        "orc.chat" => wf.orc_chat(raw, principal),
        "orc.steer_mirror" => wf.orc_steer_mirror(raw),
        "orc.approve_start" => wf.orc_approve_start(raw, principal),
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
                let id_by_agent = turns
                    .authenticate_running_agent(tid, tok)
                    .ok_or_else(|| refused("agent token does not match the running turn"))?;
                if id_by_turn.turn_id != id_by_agent.turn_id {
                    return Err(refused("agent token does not match the running turn"));
                }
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
        let (thread_id, project) = threads
            .agent_identity(token)
            .map_err(|_| refused("invalid or expired agent token"))?;
        let project_id =
            project.ok_or_else(|| refused("this agent is not working in a project"))?;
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
    let (thread_id, project) = threads
        .agent_identity(token)
        .map_err(|_| refused("invalid or expired agent token"))?;
    let project_id = project.ok_or_else(|| refused("this agent is not working in a project"))?;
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
    let started = wf.git_commit_push_start(
        serde_json::json!({
            "project_id": project_id,
            "repo_path": checkout.path.to_string_lossy(),
            "original_path": checkout.original.as_ref().map(|o| o.to_string_lossy().into_owned()),
            "hook_baseline": checkout.hook_baseline,
            "trigger": if push_only { "agent-push" } else { "agent-commit" },
            "source": "agent-tool",
            "message": raw["message"],
            "push": push_only || raw["push"].as_bool() == Some(true),
            "wait": true,
        }),
        &format!("agent:{thread_id}"),
    )?;
    let outcome = started["outcome"].as_str().unwrap_or("failed");
    let note = match outcome {
        "committed" => "Committed.",
        "pushed" => "Pushed.",
        "nothing-to-commit" => "Nothing is staged. Stage your changes with `git add`, then try again.",
        "blocked-secret" => "Stopped: a file whose name marks it as a secret is staged or in the commits to push, so nothing was committed or pushed. Unstage it, add it to .gitignore, and try again. Tamma never opens it.",
        "waiting-approval" => "Waiting for the person's OK in Tamma Desktop. Check later with tamma_workflow_status; you cannot answer it yourself.",
        "declined" => "The person said no. Nothing was committed or pushed.",
        "running" => "Still running. Check later with tamma_workflow_status.",
        _ => "It did not go through. Nothing secret was sent.",
    };
    let workflow_id = started["workflow_id"].as_str().unwrap_or_default();
    let output = wf.git_commit_push_take_output(workflow_id);
    let note = match (&output, outcome, started["reason"].as_str()) {
        (Some(_), "failed", _) => "The commit or push failed; its output is below. Fix what it reports, stage the fix, and try again.",
        (None, "failed", Some("unsafe-config")) => "Stopped: this checkout's git folder, or its own git settings, now name a program for git to run (an SSH command, credential helper, signing program, filter, include, hooks path, or another git folder) that wasn't there when your checkout was made. Nothing was committed or pushed. Undo that change, or ask the person.",
        (None, "failed", Some("changed")) => "Stopped: the branch changed while the commit was being made (a hook or another command moved it), so the commit was taken back or left alone. Nothing was pushed.",
        (None, "failed", Some("detached")) => "HEAD is not on a branch. Check out a branch, then try again.",
        _ => note,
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
    Ok(answer)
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
    if method == "orc.start_proposal" {
        if super::governance::peer_is_agent(state, peer).await {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                "agent sessions cannot see a start proposal's commands and folder",
            )
            .with_data(serde_json::json!({"code": super::governance::CODE_AGENT_FORBIDDEN})));
        }
        if !desktop {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                "only Tamma Desktop can see a start proposal's commands and folder",
            )
            .with_data(
                serde_json::json!({"code": super::governance::CODE_USER_SESSION_REQUIRED}),
            ));
        }
        return tokio::task::spawn_blocking(move || wf.orc_start_proposal(raw).map_err(rpc_error))
            .await
            .map_err(|_| RpcError::new(ErrorCode::Internal, "workflow task failed"))?;
    }
    let threads = state.threads.clone();
    let turns = state.turns.clone();
    match tokio::task::spawn_blocking(move || {
        if method.starts_with("orc.agent.")
            || matches!(
                method.as_str(),
                "orc.tool.orc.ask" | "orc.tool.orc.ask.reply"
            )
        {
            return agent_call(&wf, &turns, threads.as_deref(), &principal, &method, raw)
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
        let mut raw = raw;
        if let Some(threads) = threads {
            let project = raw["project_id"].as_str().unwrap_or("default");
            if method == "orc.chat" {
                let root = threads
                    .ensure_project_root(project, &principal)
                    .map_err(|e| RpcError::new(e.code, e.message))?;
                return wf
                    .orc_project_chat_from(raw, &principal, root, desktop)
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
        call(&wf, &principal, &method, raw).map_err(rpc_error)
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
