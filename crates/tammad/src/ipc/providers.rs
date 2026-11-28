//! `provider.*` JSON-RPC methods (Epic D3).
//!
//! Every call runs on a blocking thread against the [`ProviderHub`], which serializes state
//! changes behind its own lock and releases it while a driver (official harness or scripted
//! shim) works. Hub state changes are appended to the event store as `PROVIDER.*` events in
//! commit order through [`event_sink`]; the Desktop projection hydrates its Providers & Quotas
//! dashboard from `PROVIDER.QUOTA.UPDATED`, `PROVIDER.QUOTA.EXHAUSTED`,
//! `PROVIDER.FAILOVER.SWITCHED` and `PROVIDER.QUOTA.RECOVERED`.
//!
//! | Method | Purpose |
//! |---|---|
//! | `provider.account.register` / `list` / `remove` / `status` | Isolated multi-account registry (D3-1/2) |
//! | `provider.account.credential.set` / `signout` | Staged credential replacement and per-account sign-out |
//! | `provider.quota.snapshot` / `probe` / `redeem` | 3-tier usage, quiet probes, explicit idempotent credit redemption (D3-3) |
//! | `provider.routing.chain.set` / `simulate` / `select` | Ordered chains, tiers, policies, admission and manual switch (D3-4) |
//! | `provider.turn.run` | Fenced dispatch with automatic failover, handoff and budget admission |
//! | `provider.handoff.plan` | Context a switch would inject (D3-5) |
//! | `provider.budget.status` / `set` | Ledger buckets, budgets and price book (D3-6) |

use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use tamma_core::ErrorCode;
use tamma_providers::hub::{
    BudgetSetSpec, ChainSetSpec, CredentialSpec, RedeemSpec, RegisterSpec, RouteSpec, TurnSpec,
};
use tamma_providers::{EventSink, HubError, ProviderEvent, ProviderHub};
use tamma_store::Store;

use super::router::{params, ServerState};
use super::rpc::RpcError;

fn hub_error(e: HubError) -> RpcError {
    let err = RpcError::new(e.code, e.message);
    match e.data {
        Some(d) => err.with_data(d),
        None => err,
    }
}

/// Appends hub events to the store (failures are logged; the hub state is authoritative).
pub(crate) fn event_sink(store: Store) -> EventSink {
    Arc::new(move |e: ProviderEvent| {
        let tags: Vec<(&str, &str)> = e.tags.iter().map(|(k, v)| (*k, v.as_str())).collect();
        super::record_event(&store, e.event_type, e.payload, &tags);
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    include_removed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceParams {
    instance_id: String,
    #[serde(default)]
    expected_generation: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionalInstance {
    #[serde(default)]
    instance_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialParams {
    instance_id: String,
    #[serde(default)]
    expected_generation: Option<u64>,
    credential: CredentialSpec,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffParams {
    workflow_id: String,
    target_instance_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetStatusParams {
    #[serde(default)]
    scope: Option<String>,
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, HubError> {
    serde_json::to_value(v).map_err(|e| HubError::internal(e.to_string()))
}

fn call(hub: &ProviderHub, method: &str, raw: Option<Value>) -> Result<Value, RpcError> {
    let r = match method {
        "provider.account.register" => hub.register(params::<RegisterSpec>(raw)?),
        "provider.account.list" => Ok(hub.list(params::<ListParams>(raw)?.include_removed)),
        "provider.account.remove" => {
            let p: InstanceParams = params(raw)?;
            hub.remove(&p.instance_id, p.expected_generation)
        }
        "provider.account.status" => hub.status(&params::<InstanceParams>(raw)?.instance_id),
        "provider.account.credential.set" => {
            let p: CredentialParams = params(raw)?;
            hub.set_credential(&p.instance_id, p.expected_generation, p.credential)
        }
        "provider.account.signout" => hub.sign_out(&params::<InstanceParams>(raw)?.instance_id),
        "provider.quota.snapshot" => {
            hub.quota_snapshot(params::<OptionalInstance>(raw)?.instance_id.as_deref())
        }
        "provider.quota.probe" => hub.probe(&params::<InstanceParams>(raw)?.instance_id),
        "provider.quota.redeem" => hub.redeem(params::<RedeemSpec>(raw)?),
        "provider.routing.chain.set" => hub.set_chain(params::<ChainSetSpec>(raw)?),
        "provider.routing.simulate" => hub.simulate(params::<RouteSpec>(raw)?),
        "provider.routing.select" => hub.select(params::<RouteSpec>(raw)?),
        "provider.turn.run" => hub.run_turn(params::<TurnSpec>(raw)?),
        "provider.handoff.plan" => {
            let p: HandoffParams = params(raw)?;
            hub.plan_handoff(&p.workflow_id, &p.target_instance_id)
                .and_then(|h| to_value(&h))
        }
        "provider.budget.status" => {
            hub.budget_status(params::<BudgetStatusParams>(raw)?.scope.as_deref())
        }
        "provider.budget.set" => hub.budget_set(params::<BudgetSetSpec>(raw)?),
        other => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method `{other}`"),
            ))
        }
    };
    r.map_err(hub_error)
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let hub = state.providers.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "provider accounts are unavailable: provider state failed to open at daemon start",
        )
    })?;
    let method = method.to_owned();
    match tokio::task::spawn_blocking(move || call(&hub, &method, raw)).await {
        Ok(r) => r,
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "provider task failed")),
    }
}
