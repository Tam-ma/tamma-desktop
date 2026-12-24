//! Epic D9 + D1-3 JSON-RPC methods: the durable thread tree, local delegation and review
//! panels, the four-layer catalog and the signed legacy importer.
//!
//! Every call runs on a blocking thread against the daemon's single
//! [`tamma_threads::Threads`] runtime, which owns `TAMMA_HOME/threads/threads.sqlite`. Tree
//! transitions, receipts and their DCB events commit in one transaction and drain into the
//! event store with the outbox key as the store `command_id`.
//!
//! | Method | Story |
//! |---|---|
//! | `import.legacy_v1` / `import.status` / `import.reauth.complete` | D1-3 signed legacy import |
//! | `thread.create` / `list` / `get` / `tree` / `steer` / `queue` / `send` / `interrupt` / `respond` / `cancel` / `merge_back` / `drive` | D9-1 tree runtime |
//! | `thread.delegate` / `panel` / `capabilities` / `switch_provider` | D9-2 local delegation |
//! | `config.resolve` / `layers` / `validate` / `set_local` / `reset_section` / `provenance` / `mounts` | D9-3 layered catalog |
//!
//! Agent turns always launch through this daemon's provider hub (ADR-D7); background drives
//! run on the blocking pool via the runtime's kicker.

use std::sync::{Arc, Weak};

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_threads::{Threads, ThreadsError};

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;

pub(crate) fn handles(method: &str) -> bool {
    Threads::handles(method)
}

/// Routes delegation effects through the D4 autonomy policy (fail-safe: unknown or
/// unavailable → human).
#[derive(Debug)]
pub(crate) struct ThreadGovernance(pub Weak<tamma_workflows::Workflows>);

impl tamma_threads::Governance for ThreadGovernance {
    fn automation_on(&self) -> bool {
        // Fail closed: without the workflow service nothing may start by itself.
        self.0
            .upgrade()
            .is_some_and(|wf| wf.unprompted_work_allowed().unwrap_or(false))
    }

    fn decide(&self, action_key: &str) -> &'static str {
        let Some(wf) = self.0.upgrade() else {
            return "human";
        };
        let action_key = if action_key == "thread.agent_message.cross_project" {
            "agent-action:thread.agent_message.cross_project"
        } else {
            action_key
        };
        match wf.governance_policy_check(json!({"action_key": action_key})) {
            Ok(v) => match v["decision"].as_str() {
                Some("automated") => "automated",
                Some("denied") => "denied",
                _ => "human",
            },
            Err(_) => "human",
        }
    }
}

/// Background drives on the blocking pool (holds the runtime weakly: no reference cycle).
pub(crate) fn kicker(
    threads: &Arc<Threads>,
    handle: tokio::runtime::Handle,
) -> tamma_threads::Kicker {
    let weak = Arc::downgrade(threads);
    Arc::new(move |thread_id: String| {
        let Some(t) = weak.upgrade() else {
            return;
        };
        handle.spawn_blocking(move || {
            if let Err(e) = t.drive(&thread_id) {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("internal"),
                    "background thread drive failed"
                );
            }
        });
    })
}

fn rpc_error(e: ThreadsError) -> RpcError {
    let err = RpcError::new(e.code, e.message);
    match e.data {
        Some(d) => err.with_data(d),
        None => err,
    }
}

/// Which nested repositories stopped a merge or kept a checkout: Tamma Desktop sees their names,
/// a merge's in the message it shows. Anyone else (an agent's model, the CLI, another device)
/// gets the reason without them.
fn name_nested(result: Result<Value, RpcError>, desktop: bool) -> Result<Value, RpcError> {
    use tamma_threads::NESTED;
    match result {
        Ok(mut reply) => {
            if !desktop {
                let outcomes = reply.get_mut("outcomes").and_then(Value::as_array_mut);
                for outcome in outcomes.into_iter().flatten() {
                    if let Some(detail) = outcome["detail"].as_object_mut() {
                        detail.remove(NESTED);
                    }
                }
            }
            Ok(reply)
        }
        Err(mut e) => {
            let names = e
                .data
                .as_mut()
                .and_then(Value::as_object_mut)
                .and_then(|d| d.remove(NESTED));
            if let (true, Some(Value::String(names))) = (desktop, names) {
                e.message = format!("{} ({names})", e.message);
            }
            Err(e)
        }
    }
}

fn workflow_rpc_error(e: tamma_workflows::WorkflowError) -> RpcError {
    let err = RpcError::new(e.code, e.message);
    match e.data {
        Some(d) => err.with_data(d),
        None => err,
    }
}

fn projected_workflow_row(
    store: &tamma_store::Store,
    workflow_id: &str,
) -> Option<tamma_store::projection::ProjectionRow> {
    store.workflow_row(workflow_id).ok().flatten()
}

fn projected_work_state(status: &str) -> &str {
    match status {
        "completed" | "dry_run_completed" => "completed",
        "failed" | "rejected" => "failed",
        "cancelled" | "canceled" => "cancelled",
        "running" => "working",
        "waiting" | "escalated" => "waiting",
        other => other,
    }
}

/// Resolves a workflow run id passed to `thread.tree` or `thread.wait` when no durable thread
/// has that id (so IDs shown by `tamma threads list` work seamlessly with `tree` and `wait`).
#[allow(clippy::too_many_arguments)]
fn resolve_workflow_thread_call(
    svc: &Threads,
    workflows: Option<&tamma_workflows::Workflows>,
    store: &tamma_store::Store,
    shutdown: &tokio_util::sync::CancellationToken,
    is_agent: bool,
    method: &str,
    raw: &Value,
    original: ThreadsError,
) -> Result<Value, RpcError> {
    let Some(id) = raw
        .get("thread_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(rpc_error(original));
    };
    if method == "thread.wait" && raw.get("after_message_id").is_some_and(|v| !v.is_null()) {
        return Err(rpc_error(original));
    }
    let raw_token = raw.get("agent_token");
    let has_token_param = raw_token.is_some_and(|v| !v.is_null());
    let caller_project = if is_agent || has_token_param {
        let token = raw_token
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::InvalidRequest,
                    "agent sessions must present a valid agent_token to read threads",
                )
                .with_data(json!({"code": super::governance::CODE_AGENT_FORBIDDEN}))
            })?;
        let (_, project_id) = svc.agent_identity(token).map_err(rpc_error)?;
        Some(project_id)
    } else {
        None
    };

    if let Some(wf) = workflows {
        match wf.workflow_project_id(id) {
            Ok(project_id) => {
                if let Some(ref caller) = caller_project {
                    if *caller != project_id {
                        // Return the same NotFound as a missing id so cross-project callers
                        // cannot enumerate workflow ids in other projects.
                        return Err(rpc_error(original));
                    }
                }
                return match method {
                    "thread.tree" => {
                        let mut tree = wf.workflow_tree(id).map_err(workflow_rpc_error)?;
                        if let Ok((linked, linked_count)) =
                            svc.workflow_linked_trees(id, caller_project.as_deref())
                        {
                            if !linked.is_empty() {
                                if let Some(children) = tree["root"]["children"].as_array_mut() {
                                    children.extend(linked);
                                }
                                let existing = tree["threads"].as_i64().unwrap_or(1);
                                tree["threads"] = json!(existing + linked_count);
                            }
                        }
                        if let Some(obj) = tree.as_object_mut() {
                            obj.remove("project_id");
                        }
                        Ok(tree)
                    }
                    "thread.wait" => {
                        let timeout_ms = raw
                            .get("timeout_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or(120_000);
                        wf.workflow_wait(id, timeout_ms, || shutdown.is_cancelled())
                            .map_err(workflow_rpc_error)
                    }
                    _ => Err(rpc_error(original)),
                };
            }
            Err(e) if e.code == ErrorCode::NotFound => {}
            Err(e) => return Err(workflow_rpc_error(e)),
        }
    }

    // Fallback for projected-only workflow rows present in the event store (e.g. legacy or
    // imported history without an active workflows.sqlite row); never exposed to scoped agents.
    if caller_project.is_none() {
        if let Some(row) = projected_workflow_row(store, id) {
            return match method {
                "thread.tree" => {
                    let (linked, linked_count) = svc
                        .workflow_linked_trees(id, None)
                        .unwrap_or_else(|_| (Vec::new(), 0));
                    let title = ["title", "issue", "name", "definition_id", "issue_id"]
                        .iter()
                        .find_map(|k| row.state.get(*k).and_then(Value::as_str))
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&row.id);
                    let role = row
                        .state
                        .get("definition_id")
                        .and_then(Value::as_str)
                        .unwrap_or("workflow");
                    Ok(json!({
                        "root": {
                            "thread_id": row.id,
                            "workflow_id": row.id,
                            "kind": "workflow",
                            "role_id": role,
                            "title": title,
                            "work_state": projected_work_state(&row.status),
                            "status": row.status,
                            "depth": 0,
                            "children": linked,
                        },
                        "threads": 1 + linked_count,
                        "kind": "workflow",
                        "workflow_id": row.id,
                    }))
                }
                "thread.wait" => {
                    let timeout_ms = raw
                        .get("timeout_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(120_000);
                    if !(1000..=600_000).contains(&timeout_ms) {
                        return Err(rpc_error(ThreadsError::invalid(
                            "timeout_ms must be 1000–600000",
                        )));
                    }
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
                    loop {
                        let current =
                            projected_workflow_row(store, id).unwrap_or_else(|| row.clone());
                        let done = current.status != "running";
                        if done {
                            return Ok(json!({
                                "timed_out": false,
                                "kind": "workflow",
                                "workflow_id": current.id,
                                "status": current.status,
                                "work_state": projected_work_state(&current.status),
                                "waiting_on": Value::Null,
                                "pending_tasks": [],
                            }));
                        }
                        if shutdown.is_cancelled() {
                            return Err(RpcError::new(
                                ErrorCode::ShuttingDown,
                                "daemon is shutting down",
                            ));
                        }
                        let remaining =
                            deadline.saturating_duration_since(std::time::Instant::now());
                        if remaining.is_zero() {
                            return Ok(json!({
                                "timed_out": true,
                                "kind": "workflow",
                                "workflow_id": current.id,
                                "status": current.status,
                                "work_state": projected_work_state(&current.status),
                                "waiting_on": Value::Null,
                                "pending_tasks": [],
                            }));
                        }
                        std::thread::sleep(remaining.min(std::time::Duration::from_millis(250)));
                    }
                }
                _ => Err(rpc_error(original)),
            };
        }
    }

    Err(rpc_error(original))
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let svc = state.threads.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "threads are unavailable: thread state failed to open at daemon start",
        )
    })?;
    let is_agent = if matches!(
        method,
        "thread.messages" | "thread.get" | "thread.list" | "thread.tree" | "thread.wait"
    ) {
        let is_agent = super::governance::peer_is_agent(state, peer).await;
        let has_token = raw
            .as_ref()
            .and_then(|v| v.get("agent_token"))
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty());
        if !has_token && is_agent {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                "agent sessions must present a valid agent_token to read threads",
            )
            .with_data(json!({"code": super::governance::CODE_AGENT_FORBIDDEN})));
        }
        is_agent
    } else {
        false
    };
    let changes_config = matches!(
        method,
        "config.set_local" | "config.reset_section" | "project.jev_reasoning.set"
    );
    let changes_projects = matches!(method, "project.add" | "project.remove");
    let changes_hooks = matches!(
        method,
        "project.add" | "project.remove" | "project.git_init"
    );
    let method = method.to_owned();
    let principal = peer.principal.as_str().to_owned();
    let desktop = peer.user_session == super::UserSessionKind::DesktopCapability;
    let is_add = method == "project.add";
    let removed = (method == "project.remove")
        .then(|| {
            raw.as_ref()
                .and_then(|r| r["project_id"].as_str())
                .map(str::to_owned)
        })
        .flatten();
    let principal_for_check = principal.clone();
    let principal_for_forget = principal.clone();
    let workflows = state.workflows.clone();
    let store = state.store.clone();
    let shutdown = state.shutdown.clone();
    let raw = raw.unwrap_or(Value::Null);
    match tokio::task::spawn_blocking(move || match svc.call(&method, &principal, raw.clone()) {
        Ok(v) => Ok(v),
        Err(e)
            if e.code == ErrorCode::NotFound
                && matches!(method.as_str(), "thread.tree" | "thread.wait") =>
        {
            resolve_workflow_thread_call(
                &svc,
                workflows.as_deref(),
                &store,
                &shutdown,
                is_agent,
                &method,
                &raw,
                e,
            )
        }
        Err(e) => Err(rpc_error(e)),
    })
    .await
    {
        Ok(r) => {
            let r = name_nested(r, desktop);
            if r.is_ok() && changes_config {
                if let Some(host) = &state.saqr {
                    host.settings_changed.notify_one();
                }
            }
            // A new project: the shared flow that finds its repositories and the repository
            // check (`project-added`) both start in the background, side by side; neither
            // waits for the other.
            if let (Ok(added), true, Some(wf)) = (&r, is_add, state.workflows.clone()) {
                use tamma_workflows::shared_flows::{trigger::PROJECT_ADDED, REPOS_DISCOVER};
                let discover = serde_json::json!({
                    "flow_id": REPOS_DISCOVER,
                    "project_id": added["project_id"],
                    "trigger": PROJECT_ADDED,
                    // One ask: kept while the flow downloads, it is one start.
                    "command_id": format!("{REPOS_DISCOVER}:{PROJECT_ADDED}"),
                    "wait": true,
                });
                let principal = principal_for_check.clone();
                let wf = wf.clone();
                tokio::task::spawn_blocking(move || {
                    let out = wf.shared_flow_start(discover, &principal);
                    if let Some(reason) = discovery_not_run(&out) {
                        tracing::warn!(%reason, "repository discovery did not start");
                    }
                });
            }
            if let (Ok(added), true, Some(wf)) = (&r, is_add, state.workflows.clone()) {
                let start = serde_json::json!({
                    "project_id": added["project_id"],
                    "repo_path": added["path"],
                    "trigger": "project-added",
                    "source": "workflow",
                });
                let principal = principal_for_check;
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = wf.repo_hygiene_run(start, &principal) {
                        tracing::warn!(
                            code = e.stable_code().unwrap_or("internal"),
                            "repository check did not start"
                        );
                    }
                });
            }
            // A removed project's weekly repository check stops.
            if let (Ok(_), Some(project), Some(wf)) = (&r, removed, state.workflows.clone()) {
                let principal = principal_for_forget;
                if tokio::task::spawn_blocking(move || wf.repo_hygiene_forget(&project, &principal))
                    .await
                    .map_or(true, |r| r.is_err())
                {
                    tracing::warn!("the weekly repository check was not stopped");
                }
            }
            // The pre-commit secret check: in a new (or newly Git) project, out of a removed one.
            if r.is_ok() && changes_hooks {
                super::secret_hooks::sync_projects(state);
            }
            // A project added or removed: bind or unbind its GitHub repository for updates.
            if r.is_ok() && changes_projects {
                if let Some(github) = &state.github {
                    github.projects_changed();
                }
            }
            r
        }
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "thread task failed")),
    }
}

/// Why a new project's repository discovery ran nothing, for the log: the reason a skipped
/// start gives (`flow_unavailable` when the host has no definition), or a refusal's stable
/// code. Never an error's text. `None` when it ran.
fn discovery_not_run(
    out: &std::result::Result<Value, tamma_workflows::WorkflowError>,
) -> Option<String> {
    match out {
        Ok(out) if out["skipped"] == true => {
            Some(out["reason"].as_str().unwrap_or("unknown").to_owned())
        }
        Ok(_) => None,
        Err(e) => Some(e.stable_code().unwrap_or("internal").to_owned()),
    }
}

#[cfg(test)]
mod discovery_log_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_new_projects_discovery_that_ran_nothing_says_why() {
        let skipped = json!({"skipped": true, "reason": "flow_unavailable", "workflow_id": null});
        assert_eq!(discovery_not_run(&Ok(skipped)).unwrap(), "flow_unavailable");
        let ran = json!({"skipped": false, "reason": null, "workflow_id": "wf"});
        assert_eq!(discovery_not_run(&Ok(ran)), None);
        let off = tamma_workflows::WorkflowError::coded(
            ErrorCode::InvalidParams,
            "WORKFLOW.SHARED_FLOW.DISABLED",
            "text that stays out of the log",
        );
        assert_eq!(
            discovery_not_run(&Err(off)).unwrap(),
            "WORKFLOW.SHARED_FLOW.DISABLED"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod nested_tests {
    use super::{name_nested, RpcError};
    use serde_json::json;
    use tamma_core::ErrorCode;

    /// Only Tamma Desktop learns which nested repository stopped a merge or kept a checkout.
    #[test]
    fn only_desktop_gets_the_names_of_nested_repositories() {
        let reply = || {
            Ok(
                json!({"outcomes": [{"detail": {"reason": "kept", (tamma_threads::NESTED): "\"n\""}}]}),
            )
        };
        let shown = name_nested(reply(), true).unwrap();
        assert_eq!(
            shown["outcomes"][0]["detail"][tamma_threads::NESTED],
            "\"n\""
        );
        let shown = name_nested(reply(), false).unwrap();
        assert_eq!(shown["outcomes"][0]["detail"], json!({"reason": "kept"}));

        let refused = || {
            let data = json!({"code": "C", (tamma_threads::NESTED): "\"n\""});
            Err(RpcError::new(ErrorCode::Conflict, "Nothing was merged").with_data(data))
        };
        let e = name_nested(refused(), true).unwrap_err();
        assert_eq!(e.message, "Nothing was merged (\"n\")");
        assert_eq!(e.data, Some(json!({"code": "C"})));
        let e = name_nested(refused(), false).unwrap_err();
        assert_eq!(e.message, "Nothing was merged");
        assert_eq!(e.data, Some(json!({"code": "C"})));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod settings_tests {
    use super::ThreadGovernance;
    use std::sync::Arc;
    use tamma_threads::Governance;

    #[tokio::test]
    async fn thread_governance_reads_the_policy_saved_by_desktop() {
        let temp = tempfile::Builder::new().prefix("td").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(temp.path()).unwrap();
        let daemon = crate::start(crate::DaemonConfig::new(root.clone()))
            .await
            .unwrap();
        let mut client = crate::Client::connect_with_user_session(
            daemon.endpoint(),
            "desktop-test",
            tamma_core::UserSessionAuth::Capability {
                secret: daemon.user_session_secret().to_owned(),
            },
        )
        .await
        .unwrap();
        let requests: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/desktop-settings.json"))
                .unwrap();
        // Nothing runs by itself until the person has finished the automation tutorial.
        for name in ["tutorial", "dial"] {
            let request = &requests[name];
            client
                .call(
                    request["method"].as_str().unwrap(),
                    request["params"].clone(),
                )
                .await
                .unwrap();
        }
        daemon.shutdown().await;

        let policies = Arc::new(
            tamma_workflows::Workflows::open(
                tamma_workflows::WorkflowsConfig::for_state_root(
                    &root,
                    tamma_core::agent_pids::AgentPidRegistry::new(),
                ),
                tamma_workflows::null_sink(),
            )
            .unwrap(),
        );
        let port = ThreadGovernance(Arc::downgrade(&policies));
        assert_eq!(port.decide("effect:forge.pr.create"), "automated");
        assert_eq!(port.decide("effect:forge.pr.merge"), "human");
    }
}
