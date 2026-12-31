//! Daemon IPC surface for `blocks.v1`:
//! `blocks_v1.status`, `blocks_v1.start`, `blocks_v1.answer`, `blocks_v1.message`,
//! `blocks_v1.stop`, `blocks_v1.list`, and `blocks_v1.report`.
//!
//! While `SUPPORTED_BLOCKS_V1_PIECE == 0`, `blocks_v1.start` always refuses with
//! `UNSUPPORTED_MESSAGE` so no `blocks.v1` flow can start prematurely.

use std::sync::Arc;

use serde_json::{json, Value};

use tamma_core::ErrorCode;
use tamma_workflows::blocks_v1::{
    FORM_NAME, FORM_VERSION, SUPPORTED_BLOCKS_V1_PIECE, UNSUPPORTED_MESSAGE,
};

use super::router::ServerState;
use super::rpc::RpcError;

const fn is_piece_enabled(piece: u32) -> bool {
    piece >= 1
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        "blocks_v1.status"
            | "blocks_v1.start"
            | "blocks_v1.answer"
            | "blocks_v1.message"
            | "blocks_v1.stop"
            | "blocks_v1.list"
            | "blocks_v1.report"
            | "blocks_v1.late_no"
            | "blocks_v1.check_text"
            | "blocks_v1.open_card"
    )
}

pub async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    if method == "blocks_v1.status" {
        return Ok(json!({
            "form": FORM_NAME,
            "form_version": FORM_VERSION,
            "supported_piece": SUPPORTED_BLOCKS_V1_PIECE,
            "enabled": is_piece_enabled(SUPPORTED_BLOCKS_V1_PIECE),
        }));
    }
    if method == "blocks_v1.start" && !is_piece_enabled(SUPPORTED_BLOCKS_V1_PIECE) {
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            UNSUPPORTED_MESSAGE,
        ));
    }

    let Some(wf) = state.workflows.clone() else {
        return Err(RpcError::new(
            ErrorCode::Internal,
            "workflows service is unavailable",
        ));
    };
    if method == "blocks_v1.start" {
        // R1: when `SUPPORTED_BLOCKS_V1_PIECE >= 1` (flipped in PR 11), start the run through
        // `BlocksV1RunLoop::start_run` using the configured Brain endpoint.
        let params = raw.unwrap_or_else(|| json!({}));
        let flow = params
            .get("flow")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(ErrorCode::InvalidRequest, "missing `flow`"))?
            .to_owned();
        let computer = params
            .get("computer")
            .and_then(Value::as_str)
            .unwrap_or("desktop")
            .to_owned();
        let run_id = params
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("run-{}", uuid::Uuid::new_v4()));
        let work_key = params
            .get("work_key")
            .and_then(Value::as_str)
            .unwrap_or(&flow)
            .to_owned();
        let inputs = params.get("inputs").cloned().unwrap_or_else(|| json!({}));
        let base_url = params
            .get("server_url")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                state
                    .brain
                    .as_ref()
                    .and_then(|b| b.store().settings().ok().map(|s| s.brain_url))
            })
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::InvalidRequest,
                    "Tamma AI server is not configured for blocks.v1",
                )
            })?;
        let client = tamma_brain_client::blocks_v1::BlocksV1Client::new(
            base_url,
            None,
            SUPPORTED_BLOCKS_V1_PIECE,
        )
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        let run_loop = crate::blocks_v1_loop::BlocksV1RunLoop::new(wf, client);
        let req = tamma_brain_client::blocks_v1::RunsStartRequest {
            run_id: run_id.clone(),
            computer,
            flow,
            inputs,
        };
        let outcome = run_loop
            .start_run(&req, &work_key)
            .await
            .map_err(|e| RpcError::new(ErrorCode::Internal, e))?;
        return Ok(json!({
            "run_id": run_id,
            "outcome": format!("{outcome:?}"),
        }));
    }
    let method_owned = method.to_owned();
    let params = raw.unwrap_or_else(|| json!({}));
    tokio::task::spawn_blocking(move || match method_owned.as_str() {
        "blocks_v1.start" => wf.blocks_v1_start(params),
        "blocks_v1.answer" => wf.blocks_v1_answer(params),
        "blocks_v1.message" => wf.blocks_v1_message(params),
        "blocks_v1.stop" => wf.blocks_v1_stop(params),
        "blocks_v1.list" => wf.blocks_v1_list(),
        "blocks_v1.report" => wf.blocks_v1_report(params),
        "blocks_v1.late_no" => wf.blocks_v1_late_no(params),
        "blocks_v1.check_text" => wf.blocks_v1_check_text(params),
        "blocks_v1.open_card" => wf.blocks_v1_get_open_card(params),
        _ => Err(tamma_workflows::WorkflowError::invalid(
            "unknown blocks_v1 method",
        )),
    })
    .await
    .map_err(|e| RpcError::new(ErrorCode::Internal, format!("blocks_v1 worker failed: {e}")))?
    .map_err(|e| RpcError::new(e.code, e.message))
}
