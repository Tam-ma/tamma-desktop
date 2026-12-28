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

    fn decide_for(&self, action_key: &str, account_id: &str) -> Decision {
        let decision = self.decide(action_key);
        let floor = tamma_decide::env_floor::live_connector_floor(action_key, account_id);
        if floor == tamma_decide::env_floor::Floor::Auto {
            return decision;
        }
        let dial = self
            .0
            .upgrade()
            .and_then(|wf| wf.governance_dial_get().ok())
            .and_then(|v| v["effective_value"].as_u64())
            .map_or(0, |v| u8::try_from(v).unwrap_or(0));
        raise_with_floor(decision, floor, dial)
    }
}

/// Raises a connector decision with the environment access floor; never lowers it.
fn raise_with_floor(
    decision: Decision,
    floor: tamma_decide::env_floor::Floor,
    dial: u8,
) -> Decision {
    use tamma_decide::env_floor::{Floor, ASK_LEVEL};
    match (decision, floor) {
        (Decision::Denied, _) | (_, Floor::Never) => Decision::Denied,
        (_, Floor::Human) => Decision::Human,
        (_, Floor::Ask) if dial < ASK_LEVEL => Decision::Human,
        (d, _) => d,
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
    if matches!(
        method,
        "connector.account.resources"
            | "connector.project_repo.confirm"
            | "connector.project_repo.remove"
            | "connector.project_local_only.set"
            | "connector.repo_consent.record"
            | "connector.sync.remove"
    ) && peer.user_session != super::UserSessionKind::DesktopCapability
    {
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            format!("`{method}` is only allowed from the Tamma Desktop window"),
        )
        .with_data(json!({"code": super::CODE_USER_SESSION_REQUIRED})));
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_decide::env_floor::Floor;

    #[test]
    fn the_environment_floor_only_raises_connector_decisions() {
        let all = [Decision::Automated, Decision::Human, Decision::Denied];
        let rank = |d: Decision| match d {
            Decision::Automated => 0,
            Decision::Human => 1,
            Decision::Denied => 2,
        };
        for d in all {
            for floor in [Floor::Auto, Floor::Ask, Floor::Human, Floor::Never] {
                for dial in [0, 75, 85, 100] {
                    let raised = raise_with_floor(d, floor, dial);
                    assert!(rank(raised) >= rank(d), "{d:?} {floor:?} {dial}");
                }
            }
        }
        assert_eq!(
            raise_with_floor(Decision::Automated, Floor::Ask, 75),
            Decision::Human
        );
        assert_eq!(
            raise_with_floor(Decision::Automated, Floor::Ask, 85),
            Decision::Automated
        );
        assert_eq!(
            raise_with_floor(Decision::Human, Floor::Never, 100),
            Decision::Denied
        );
    }
    #[test]
    fn the_live_connector_floor_refuses_user_data_at_any_dial() {
        if !crate::test_support::isolated(|_| {}) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        tamma_decide::env_floor::set_state_root(dir.path());
        let wf = Arc::new(
            tamma_workflows::Workflows::open(
                crate::DaemonConfig::new(root).workflows,
                tamma_workflows::null_sink(),
            )
            .unwrap(),
        );
        tamma_workflows::tutorial::testing::seed_finished(&dir.path().join("workflows")).unwrap();
        let policy = WorkflowGovernance(Arc::downgrade(&wf));
        for dial in [0, 85, 100] {
            wf.governance_dial_set(json!({"value":dial}), "fixture")
                .unwrap();
            assert_eq!(
                policy.decide_for("effect:env.userdata.read", "unlabeled"),
                Decision::Denied
            );
        }
        drop(wf);
        assert_eq!(policy.decide("effect:env.observe.read"), Decision::Human);
    }
}
