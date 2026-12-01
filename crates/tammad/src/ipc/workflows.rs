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
//! | `governance.dial.get` / `dial.set` / `policy.check` | D4-5 autonomy dial and Action Catalog |
//! | `task.inbox` / `respond` | D4-5 revisioned Task View (first completion wins) |
//! | `schedule.create` / `list` / `pause` / `resume` / `run_now` / `history` / `trigger` | D4-6 schedule ledger |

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
        "governance.dial.get" => wf.governance_dial_get(),
        "governance.dial.set" => wf.governance_dial_set(raw, principal),
        "governance.dial.request" => wf.governance_dial_request(raw, principal, false),
        "governance.policy.check" => wf.governance_policy_check(raw),
        "task.inbox" => wf.task_inbox(raw),
        "task.respond" => wf.task_respond(raw, principal),
        "schedule.create" => wf.schedule_create(raw, principal),
        "schedule.list" => wf.schedule_list(raw),
        "schedule.pause" => wf.schedule_pause(raw, principal),
        "schedule.resume" => wf.schedule_resume(raw, principal),
        "schedule.run_now" => wf.schedule_run_now(raw, principal),
        "schedule.history" => wf.schedule_history(raw),
        "schedule.trigger" => wf.schedule_trigger(raw),
        other => Err(WorkflowError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

/// `orc.agent.*`: only a **running** provider turn may ask, and only for itself. The workflow,
/// project and role come from the daemon's own record of that turn; caller-supplied ids are
/// cross-checked, never trusted. Answers to a Needs-you question still go only through
/// `task.respond` (Desktop session gate).
fn agent_call(
    wf: &Workflows,
    turns: &tamma_providers::turns::ActiveTurnRegistry,
    principal: &str,
    method: &str,
    raw: Value,
) -> Result<Value, WorkflowError> {
    let turn_id = raw["turn_id"].as_str().unwrap_or_default();
    let Some(identity) = turns.running_identity(turn_id) else {
        return Err(WorkflowError::new(
            ErrorCode::InvalidRequest,
            "only a running agent can ask its project's Tamma, and only for its own turn",
        ));
    };
    let session = tamma_workflows::orc::agent::AgentSession::from(identity);
    match method {
        "orc.agent.request" => wf.orc_agent_request(raw, principal, &session),
        "orc.agent.reply" => wf.orc_agent_reply(raw, &session),
        other => Err(WorkflowError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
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
    let threads = state.threads.clone();
    let turns = state.turns.clone();
    match tokio::task::spawn_blocking(move || {
        if method.starts_with("orc.agent.") {
            return agent_call(&wf, &turns, &principal, &method, raw).map_err(rpc_error);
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
                    .orc_project_chat(raw, &principal, root)
                    .map_err(rpc_error);
            } else if method == "workflow.start" && raw["repo_path"].is_null() {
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
