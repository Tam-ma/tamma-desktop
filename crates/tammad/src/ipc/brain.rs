//! `brain.*` JSON-RPC methods (Wave 14C): the Tamma AI remote workflow Brain client.
//!
//! | Method | Purpose |
//! |---|---|
//! | `brain.status` | Mode (`free_basic_local` / `paid_tamma_ai`), URL, device id + thumbprint, sign-in |
//! | `brain.configure` | `{ tamma_ai_enabled?, brain_url? }` (https, or loopback http for dev) |
//! | `brain.auth.set_session` / `clear_session` | Store / remove the seat bearer (`0600` file; never echoed) |
//! | `brain.login.start` | `{ label? }` — browser sign-in (RFC 8628 device flow at the identity portal) |
//! | `brain.login.status` / `cancel` | `{ login_id? }` — pending / completed / denied / expired / failed / cancelled |
//! | `brain.logout` | Revoke the refresh value at the portal (best effort) and remove the session |
//! | `brain.device.register` / `revoke` | Device-bound DPoP key enrolment and revocation |
//! | `brain.run.start` | Server-side `workflow_id` + issue context only (no custom workflows) |
//! | `brain.run.status` / `list` / `cancel` | Opaque run metadata (never directive content) |
//! | `brain.run.pending` | `{ run_id }`: questions / approvals the run (or a child) waits on |
//! | `brain.run.respond` | `{ run_id, wait_id, choice, answer?, answered_by? }`: answer one (sent to `/v1/workflows/respond` only) |
//! | `brain.run.events` | `{ run_id, after_seq? }`: the run's ids-only events from the Brain |
//! | `brain.github.status` | Tamma Desktop GitHub App: connected, bound repos, last update, problem |
//! | `brain.github.connect.start` / `status` / `cancel` | Browser install; the ticket comes back to a loopback port |
//! | `brain.github.connect.code` | `{ code }` — the code GitHub's page shows when no port could be opened |
//! | `brain.github.disconnect` / `sync` | Unbind and forget / re-check bindings now |
//!
//! Free mode (Tamma AI OFF, the default) never reaches the Brain: every Brain method fails
//! locally with `ENTITLEMENT.TAMMA_AI_REQUIRED`. Only the explicit, user-initiated sign-in /
//! sign-out talks to the Tamma Desktop identity portal. The seat value, refresh value and
//! device code are never returned (sign-in responses carry the user code and verification
//! link only), and none of these methods write events, so they can never reach the event
//! store or logs.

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
        | BrainClientError::ConsentRequired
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
    if method.starts_with("brain.github.") {
        return github(state, method, raw).await;
    }
    let brain = brain_of(state)?;
    let r = match method {
        "brain.status" => {
            params::<Empty>(raw)?;
            brain.status()
        }
        "brain.workflow_consent" => {
            params::<Empty>(raw)?;
            brain.accept_workflow_consent()
        }
        "brain.configure" => brain.configure_and_register(params(raw)?).await,
        "brain.auth.set_session" => brain.set_session(params(raw)?).await,
        "brain.auth.clear_session" => {
            params::<Empty>(raw)?;
            brain.clear_session()
        }
        "brain.login.start" => brain.login_start(params(raw)?).await,
        "brain.login.status" => brain.login_status(params(raw)?),
        "brain.login.cancel" => brain.login_cancel(params(raw)?),
        "brain.logout" => {
            params::<Empty>(raw)?;
            brain.logout().await
        }
        "brain.device.register" => brain.register_device(params(raw)?).await,
        "brain.device.revoke" => brain.revoke_device(params(raw)?).await,
        "brain.run.start" => {
            let p = params(raw)?;
            // Until the automation tutorial is finished, nothing is sent to Tamma AI and no run
            // starts: its steps could only be refused one by one. Say so up front instead.
            if !state
                .workflows
                .as_ref()
                .is_some_and(|w| w.unprompted_work_allowed().unwrap_or(false))
            {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    tamma_workflows::tutorial::REQUIRED_MESSAGE,
                )
                .with_data(json!({"code": "TUTORIAL.REQUIRED"})));
            }
            // Tamma AI's own checks first; then its steps run on the accounts, as the roles a
            // `tamma-ai.*` workflow also needs ranked.
            brain.check_can_run().map_err(rpc_error)?;
            super::providers::require_ready_for(
                state,
                None,
                tamma_providers::roles::TAMMA_AI_ROUTING_ROLES,
            )?;
            brain.run_start(p).await
        }
        "brain.run.status" => brain.run_status(params(raw)?),
        "brain.run.list" => brain.run_list(params(raw)?),
        "brain.run.cancel" => brain.run_cancel(params(raw)?),
        "brain.run.pending" => brain.run_pending(params(raw)?),
        "brain.run.respond" => brain.run_respond(params(raw)?).await,
        "brain.run.events" => brain.run_events(params(raw)?).await,
        other => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method `{other}`"),
            ))
        }
    };
    let mut value = r.map_err(rpc_error)?;
    if matches!(
        method,
        "brain.run.start" | "brain.run.status" | "brain.run.list"
    ) {
        let annotate = |run: &mut Value| -> Result<(), RpcError> {
            if run["depth"].as_u64().is_some_and(|d| d > 0) {
                return Ok(());
            }
            if let (Some(w), Some(id)) = (&state.workflows, run["run_id"].as_str()) {
                if let Some(check) = w
                    .recorded_brain_completion(id)
                    .map_err(|e| RpcError::new(e.code, e.message))?
                {
                    // The server said completed, Tamma's own check did not pass: the run is
                    // reported as not done, never as completed.
                    if run["status"] == "completed" && check["verdict"] != "all_done" {
                        run["server_status"] = json!("completed");
                        run["status"] = json!("not_done");
                    }
                    run["completion_check"] = check;
                }
            }
            Ok(())
        };
        if let Some(runs) = value["runs"].as_array_mut() {
            for run in runs {
                annotate(run)?;
            }
        } else {
            annotate(&mut value)?;
        }
    }
    Ok(value)
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CodeParams {
    code: String,
}

/// `brain.github.*`: the Tamma Desktop GitHub App. Answers never carry a ticket or token.
async fn github(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let app = state.github.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "GitHub updates are unavailable: Tamma AI state failed to open at start-up",
        )
        .with_data(json!({"code": "BRAIN.UNAVAILABLE"}))
    })?;
    let r = match method {
        "brain.github.status" | "brain.github.connect.status" => {
            params::<Empty>(raw)?;
            app.status()
        }
        "brain.github.connect.start" => {
            params::<Empty>(raw)?;
            app.connect_start().await.and_then(|_| app.status())
        }
        "brain.github.connect.code" => {
            let p: CodeParams = params(raw)?;
            if p.code.len() > 64 {
                return Err(RpcError::new(ErrorCode::InvalidParams, "code is too long"));
            }
            app.connect_code(&p.code).await.and_then(|_| app.status())
        }
        "brain.github.connect.cancel" => {
            params::<Empty>(raw)?;
            app.connect_cancel()
        }
        "brain.github.disconnect" => {
            params::<Empty>(raw)?;
            app.disconnect().await
        }
        "brain.github.sync" => {
            params::<Empty>(raw)?;
            app.sync_now()
        }
        other => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method `{other}`"),
            ))
        }
    };
    r.map_err(rpc_error)
}
