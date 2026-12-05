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
    if matches!(
        method,
        "thread.messages" | "thread.get" | "thread.list" | "thread.tree"
    ) {
        let has_token = raw
            .as_ref()
            .and_then(|v| v.get("agent_token"))
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty());
        if !has_token && super::governance::peer_is_agent(state, peer).await {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                "agent sessions must present a valid agent_token to read threads",
            )
            .with_data(json!({"code": super::governance::CODE_AGENT_FORBIDDEN})));
        }
    }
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
    let raw = raw.unwrap_or(Value::Null);
    match tokio::task::spawn_blocking(move || svc.call(&method, &principal, raw)).await {
        Ok(r) => {
            if r.is_ok() && changes_config {
                if let Some(host) = &state.saqr {
                    host.settings_changed.notify_one();
                }
            }
            // A new project gets a repository check (`project-added`), in the background.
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
            r.map_err(rpc_error)
        }
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "thread task failed")),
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
