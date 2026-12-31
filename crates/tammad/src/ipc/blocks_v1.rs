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

fn shared_run_loop(
    state: &Arc<ServerState>,
    wf: Arc<tamma_workflows::Workflows>,
    base_url: String,
) -> Result<Arc<crate::blocks_v1_loop::BlocksV1RunLoop>, RpcError> {
    let mut map = state
        .blocks_v1_loops
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = map.get(&base_url) {
        return Ok(existing.clone());
    }
    let client = tamma_brain_client::blocks_v1::BlocksV1Client::new(
        base_url.clone(),
        None,
        SUPPORTED_BLOCKS_V1_PIECE,
    )
    .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    let run_loop = Arc::new(crate::blocks_v1_loop::BlocksV1RunLoop::new(wf, client));
    map.insert(base_url, run_loop.clone());
    Ok(run_loop)
}

fn spawn_drive_tick(
    run_loop: Arc<crate::blocks_v1_loop::BlocksV1RunLoop>,
    wf: Arc<tamma_workflows::Workflows>,
    run_id: String,
) {
    tokio::spawn(async move {
        let mut port = crate::blocks_v1_loop::DaemonDriverPort::new(
            wf.blocks_v1_db_path(),
            Vec::new(),
            Box::new(crate::blocks_v1_loop::UnavailableStepExecutor),
        );
        // Fail closed (`old_ai_confirmed_gone = false`) so the unfinished-AI restart gate is
        // never bypassed without an explicit process check; keep yielding and continuing until
        // the run reaches a card wait, end, mismatch, or refusal.
        loop {
            match run_loop
                .drive_until_waiting(&run_id, &mut port, false, 32)
                .await
            {
                Ok(
                    crate::blocks_v1_loop::LoopTickOutcome::BlockReady { .. }
                    | crate::blocks_v1_loop::LoopTickOutcome::Stepped { .. }
                    | crate::blocks_v1_loop::LoopTickOutcome::ReportSaved { .. },
                ) => {
                    tokio::task::yield_now().await;
                }
                _ => break,
            }
        }
    });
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
        // the shared `BlocksV1RunLoop` and immediately spawn a background drive tick.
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
        let run_loop = shared_run_loop(state, wf.clone(), base_url)?;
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
        if matches!(
            outcome,
            crate::blocks_v1_loop::LoopTickOutcome::BlockReady { .. }
        ) {
            spawn_drive_tick(run_loop, wf, run_id.clone());
        }
        return Ok(json!({
            "run_id": run_id,
            "outcome": format!("{outcome:?}"),
        }));
    }
    let method_owned = method.to_owned();
    let params = raw.unwrap_or_else(|| json!({}));
    let wf_for_drive = wf.clone();
    let res = tokio::task::spawn_blocking(move || match method_owned.as_str() {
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
    .map_err(|e| RpcError::new(e.code, e.message))?;

    // When `SUPPORTED_BLOCKS_V1_PIECE >= 1`, wake the shared run loop after person answers,
    // stop, or late-no so the run continues driving automatically.
    if is_piece_enabled(SUPPORTED_BLOCKS_V1_PIECE)
        && matches!(
            method,
            "blocks_v1.answer" | "blocks_v1.stop" | "blocks_v1.late_no"
        )
    {
        if let Some(run_id) = res.get("run_id").and_then(Value::as_str) {
            if let Some(base_url) = state
                .brain
                .as_ref()
                .and_then(|b| b.store().settings().ok().map(|s| s.brain_url))
            {
                if let Ok(run_loop) = shared_run_loop(state, wf_for_drive.clone(), base_url) {
                    spawn_drive_tick(run_loop, wf_for_drive, run_id.to_owned());
                }
            }
        }
    }
    Ok(res)
}
