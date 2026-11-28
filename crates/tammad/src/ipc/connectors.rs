//! Epic D8 JSON-RPC methods: connector accounts, sync, branch stacks, forge pull requests and
//! CI, and the Linear / GitHub Projects v2 / Jira trackers.
//!
//! Every call runs on a blocking thread against the daemon's single
//! [`tamma_connectors::Connectors`] runtime, which owns
//! `TAMMA_HOME/connectors/connectors.sqlite`. Cache rows, receipts and their DCB events commit
//! in one transaction (a transactional outbox) and are drained into the event store with the
//! outbox key as the store `command_id`, so redelivery after a crash is idempotent.
//!
//! | Method | Story |
//! |---|---|
//! | `connector.account.bind` / `list` / `remove` / `status`, `connector.sync.run` | D8-1 accounts, vault, sync cache |
//! | `stack.create` / `list` / `status` / `restack` / `merge` | D8-2 branch stacks |
//! | `forge.pr.create` / `read` / `list` / `review` / `respond` / `merge`, `forge.ci.checks` / `logs` / `rerun` | D8-3 forges |
//! | `tracker.linear.graph` / `issue.list` / `issue.update` / `doc.publish` / `doc.reconcile` | D8-4 Linear |
//! | `tracker.github_projects.fields` / `update`, `tracker.jira.sprints` / `transitions` / `transition` | D8-5 Projects v2 and Jira |
//!
//! Effects are routed through the D4 Action Catalog ([`WorkflowGovernance`]); a `human`
//! decision requires the caller to resend with `confirmed: true`.

use std::sync::{Arc, Weak};

use serde_json::{json, Value};
use tamma_connectors::{ConnectorError, Connectors, Decision, Governance};
use tamma_core::ErrorCode;

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;

pub(crate) fn handles(method: &str) -> bool {
    Connectors::handles(method)
}

/// Routes connector effects through the D4 autonomy policy (fail-safe: unknown or
/// unavailable → human).
#[derive(Debug)]
pub(crate) struct WorkflowGovernance(pub Weak<tamma_workflows::Workflows>);

impl Governance for WorkflowGovernance {
    fn decide(&self, action_key: &str) -> Decision {
        let Some(wf) = self.0.upgrade() else {
            return Decision::Human;
        };
        match wf.governance_policy_check(json!({"action_key": action_key})) {
            Ok(v) => match v["decision"].as_str() {
                Some("automated") => Decision::Automated,
                Some("denied") => Decision::Denied,
                _ => Decision::Human,
            },
            Err(_) => Decision::Human,
        }
    }
}

/// Accepted-document source for publication: the D4 document registry.
pub(crate) fn document_source(
    wf: &Arc<tamma_workflows::Workflows>,
) -> tamma_connectors::DocumentSource {
    let weak = Arc::downgrade(wf);
    Arc::new(move |id: &str| {
        let wf = weak
            .upgrade()
            .ok_or_else(|| ConnectorError::internal("the workflow runtime is shutting down"))?;
        wf.document_get(json!({"document_id": id}))
            .map_err(|e| ConnectorError::new(e.code, e.message))
    })
}

fn rpc_error(e: ConnectorError) -> RpcError {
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
    let svc = state.connectors.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "connectors are unavailable: connector state failed to open at daemon start",
        )
    })?;
    let method = method.to_owned();
    let principal = peer.principal.as_str().to_owned();
    let raw = raw.unwrap_or(Value::Null);
    match tokio::task::spawn_blocking(move || svc.call(&method, &principal, raw)).await {
        Ok(r) => r.map_err(rpc_error),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "connector task failed")),
    }
}
