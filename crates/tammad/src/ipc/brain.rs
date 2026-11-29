//! `brain.*` JSON-RPC methods (Wave 14C): the Tamma AI remote workflow Brain client.
//!
//! | Method | Purpose |
//! |---|---|
//! | `brain.status` | Mode (`free_basic_local` / `paid_tamma_ai`), URL, device id + thumbprint, sign-in |
//! | `brain.configure` | `{ tamma_ai_enabled?, brain_url? }` (https, or loopback http for dev) |
//! | `brain.auth.set_session` / `clear_session` | Store / remove the seat bearer (`0600` file; never echoed) |
//! | `brain.device.register` / `revoke` | Device-bound DPoP key enrolment and revocation |
//! | `brain.run.start` | Server-side `workflow_id` + issue context only (no custom workflows) |
//! | `brain.run.status` / `list` / `cancel` | Opaque run metadata (never directive content) |
//!
//! Free mode (Tamma AI OFF, the default) never reaches the network: every networked method
//! fails locally with `ENTITLEMENT.TAMMA_AI_REQUIRED`. The seat bearer is accepted only by
//! `brain.auth.set_session`, is never returned, and none of these methods write events, so it
//! can never reach the event store or logs.

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_brain_client::{BrainClientError, BrainService};
use tamma_core::ErrorCode;

use super::router::{params, ServerState};
use super::rpc::RpcError;

pub(crate) fn handles(method: &str) -> bool {
    method.starts_with("brain.")
}

fn rpc_error(e: BrainClientError) -> RpcError {
    let kind = match &e {
        BrainClientError::Invalid(_) | BrainClientError::InvalidUrl(_) => ErrorCode::InvalidParams,
        BrainClientError::NotFound(_) => ErrorCode::NotFound,
        BrainClientError::TammaAiDisabled
        | BrainClientError::NotSignedIn
        | BrainClientError::DeviceNotRegistered => ErrorCode::InvalidRequest,
        BrainClientError::Api { status: 409, .. } => ErrorCode::Conflict,
        BrainClientError::Api { status: 404, .. } => ErrorCode::NotFound,
        _ => ErrorCode::Internal,
    };
    let mut data = json!({"code": e.stable_code()});
    if let Some(s) = e.http_status() {
        data["status"] = json!(s);
    }
    if let Some(ms) = e.retry_after_ms() {
        data["retry_after_ms"] = json!(ms);
    }
    RpcError::new(kind, e.to_string()).with_data(data)
}

fn brain_of(state: &ServerState) -> Result<Arc<BrainService>, RpcError> {
    state.brain.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "Tamma AI is unavailable: brain state failed to open at daemon start",
        )
        .with_data(json!({"code": "BRAIN.UNAVAILABLE"}))
    })
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let brain = brain_of(state)?;
    let r = match method {
        "brain.status" => {
            params::<Empty>(raw)?;
            brain.status()
        }
        "brain.configure" => brain.configure(params(raw)?),
        "brain.auth.set_session" => brain.set_session(params(raw)?).await,
        "brain.auth.clear_session" => {
            params::<Empty>(raw)?;
            brain.clear_session()
        }
        "brain.device.register" => brain.register_device(params(raw)?).await,
        "brain.device.revoke" => brain.revoke_device(params(raw)?).await,
        "brain.run.start" => brain.run_start(params(raw)?).await,
        "brain.run.status" => brain.run_status(params(raw)?),
        "brain.run.list" => brain.run_list(params(raw)?),
        "brain.run.cancel" => brain.run_cancel(params(raw)?),
        other => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method `{other}`"),
            ))
        }
    };
    r.map_err(rpc_error)
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
