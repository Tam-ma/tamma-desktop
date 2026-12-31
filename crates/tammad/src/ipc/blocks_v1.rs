//! Daemon IPC surface for `blocks.v1`:
//! `blocks_v1.status`, `blocks_v1.start`, `blocks_v1.answer`, `blocks_v1.message`,
//! `blocks_v1.stop`, `blocks_v1.list`, and `blocks_v1.report`.
//!
//! While `SUPPORTED_BLOCKS_V1_PIECE == 0`, `blocks_v1.start` always refuses with
//! `UNSUPPORTED_MESSAGE` so no `blocks.v1` flow can start prematurely.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use tamma_brain_client::blocks_v1::{AuthHeadersFuture, DynamicRequestAuth, RequestAuth};
use tamma_core::ErrorCode;
use tamma_workflows::blocks_v1::{
    FORM_NAME, FORM_VERSION, SUPPORTED_BLOCKS_V1_PIECE, UNSUPPORTED_MESSAGE,
};

use super::router::ServerState;
use super::rpc::RpcError;

/// Dynamic per-request auth provider backed by `BrainService` (U7): fetches a fresh seat Bearer
/// token and signs a fresh `(method, path)`-bound DPoP proof on every HTTP call. Returning `None`
/// signals signed-out (`ReauthRequired`, waiting, never ending the run).
struct BrainDynamicAuth(Arc<tamma_brain_client::BrainService>);

impl DynamicRequestAuth for BrainDynamicAuth {
    fn auth_headers<'a>(&'a self, method: &'a str, path: &'a str) -> AuthHeadersFuture<'a> {
        Box::pin(async move {
            let bearer = self.0.seat_bearer().await.ok()?;
            let device = self.0.device().ok()?;
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(0))
                .unwrap_or(0);
            let proof = device
                .sign_dpop(method, path, bearer.as_str(), now_ms, None)
                .ok()?;
            Some((bearer.as_str().to_owned(), proof))
        })
    }
}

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
    let mut client = tamma_brain_client::blocks_v1::BlocksV1Client::new(
        base_url.clone(),
        None,
        SUPPORTED_BLOCKS_V1_PIECE,
    )
    .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    if let Some(brain) = state.brain.clone() {
        client = client.with_auth(RequestAuth {
            bearer_token: None,
            dpop_signer: None,
            dynamic_auth: Some(Arc::new(BrainDynamicAuth(brain))),
        });
    }
    let run_loop = Arc::new(crate::blocks_v1_loop::BlocksV1RunLoop::new(wf, client));
    map.insert(base_url, run_loop.clone());
    Ok(run_loop)
}

/// Spawns the daemon-wide `blocks.v1` caretaker task (U3/U6):
/// - On daemon startup, retries any unresolved sent starts (with the exact same `run_id`) and
///   drives all open runs (`where` first).
/// - On `RetryLater` (no network, 429, 503, 426, signed out), retries with growing backoff
///   (capped at 60s, never ending a run on timeout) OR wakes immediately when
///   `state.blocks_v1_connected` fires (sign-in / connection back).
/// - Exits cleanly on `state.shutdown`.
pub fn spawn_caretaker(state: Arc<ServerState>) {
    if !is_piece_enabled(SUPPORTED_BLOCKS_V1_PIECE) {
        return;
    }
    tokio::spawn(async move {
        let mut backoff_secs: u64 = 1;
        loop {
            if state.shutdown.is_cancelled() {
                break;
            }
            let mut any_retry_later = false;
            if let (Some(wf), Some(base_url)) = (
                state.workflows.clone(),
                state
                    .brain
                    .as_ref()
                    .and_then(|b| b.store().settings().ok().map(|s| s.brain_url)),
            ) {
                if let Ok(run_loop) = shared_run_loop(&state, wf.clone(), base_url) {
                    let results = tokio::select! {
                        () = state.shutdown.cancelled() => break,
                        res = run_loop.drive_open_runs_once(|run_id| {
                            let (project_id, run_folder) = resolve_run_folder(&wf, run_id);
                            let executor = crate::blocks_v1_executor::DaemonStepExecutor::new(
                                state.providers.clone(),
                                wf.clone(),
                                run_id.to_owned(),
                                project_id,
                                run_folder,
                            );
                            crate::blocks_v1_loop::DaemonDriverPort::new(
                                wf.blocks_v1_db_path(),
                                Vec::new(),
                                Box::new(executor),
                            )
                        }) => res,
                    };
                    any_retry_later = results.iter().any(|(_, o)| {
                        matches!(o, crate::blocks_v1_loop::LoopTickOutcome::RetryLater { .. })
                    });
                }
            }
            let wait_dur = if any_retry_later {
                let d = Duration::from_secs(backoff_secs);
                backoff_secs = (backoff_secs.saturating_mul(2)).min(60);
                d
            } else {
                backoff_secs = 1;
                Duration::from_secs(30)
            };
            tokio::select! {
                () = state.shutdown.cancelled() => break,
                () = state.blocks_v1_connected.notified() => {
                    backoff_secs = 1;
                }
                () = tokio::time::sleep(wait_dur) => {}
            }
        }
    });
}

/// Extracts local-only `(project_id, run_folder)` from `params` (or legacy keys in `inputs`) and
/// strips all local filesystem path keys (`workspace_path`, `repo_path`, `folder`, `run_folder`)
/// from `inputs` so the server never receives local folder paths (W8).
pub fn extract_and_strip_local_meta(
    params: &Value,
    inputs: &mut Value,
) -> (Option<String>, Option<String>) {
    let pick_str = |v: &Value, keys: &[&str]| -> Option<String> {
        for k in keys {
            if let Some(s) = v.get(*k).and_then(Value::as_str) {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_owned());
                }
            }
        }
        None
    };
    let project_id =
        pick_str(params, &["project_id"]).or_else(|| pick_str(inputs, &["project_id"]));
    let folder_keys = ["run_folder", "workspace_path", "repo_path", "folder"];
    let run_folder = pick_str(params, &folder_keys).or_else(|| pick_str(inputs, &folder_keys));
    if let Some(obj) = inputs.as_object_mut() {
        for k in folder_keys {
            obj.remove(k);
        }
    }
    (project_id, run_folder)
}

fn resolve_run_folder(
    wf: &tamma_workflows::Workflows,
    run_id: &str,
) -> (Option<String>, Option<std::path::PathBuf>) {
    if let Ok(Some((project_id, folder))) = wf.blocks_v1_load_run_local_meta(run_id) {
        return (
            project_id.filter(|s| !s.trim().is_empty()),
            folder
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from),
        );
    }
    (None, None)
}

fn spawn_drive_tick(
    state: Arc<ServerState>,
    run_loop: Arc<crate::blocks_v1_loop::BlocksV1RunLoop>,
    wf: Arc<tamma_workflows::Workflows>,
    run_id: String,
) {
    tokio::spawn(async move {
        let (project_id, run_folder) = resolve_run_folder(&wf, &run_id);
        let executor = crate::blocks_v1_executor::DaemonStepExecutor::new(
            state.providers.clone(),
            wf.clone(),
            run_id.clone(),
            project_id,
            run_folder,
        );
        let mut port = crate::blocks_v1_loop::DaemonDriverPort::new(
            wf.blocks_v1_db_path(),
            Vec::new(),
            Box::new(executor),
        );
        // U4: `old_ai_confirmed_gone = false` triggers `BlocksV1RunLoop`'s real OS PID + start-time
        // verification (`blocks_v1_confirm_old_ai_gone`). Keep yielding and continuing until the
        // run reaches a card wait, end, mismatch, or refusal.
        while let Ok(
            crate::blocks_v1_loop::LoopTickOutcome::BlockReady { .. }
            | crate::blocks_v1_loop::LoopTickOutcome::Stepped { .. }
            | crate::blocks_v1_loop::LoopTickOutcome::ReportSaved { .. },
        ) = run_loop
            .drive_until_waiting(&run_id, &mut port, false, 32)
            .await
        {
            tokio::task::yield_now().await;
        }
    });
}

fn cancel_active_run_on_all_loops(state: &Arc<ServerState>, run_id: &str) {
    let loops: Vec<Arc<crate::blocks_v1_loop::BlocksV1RunLoop>> = state
        .blocks_v1_loops
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .values()
        .cloned()
        .collect();
    for rl in loops {
        rl.cancel_run(run_id);
    }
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
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let work_key = params
            .get("work_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::new(ErrorCode::InvalidRequest, "missing `work_key`"))?
            .to_owned();
        let mut inputs = params.get("inputs").cloned().unwrap_or_else(|| json!({}));
        let (local_project_id, local_run_folder) =
            extract_and_strip_local_meta(&params, &mut inputs);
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
        // U6: read-only lookup for an existing pending start for `(work_key, flow)` so a second
        // press reuses its exact saved `run_id` and request payload WITHOUT pre-recording a new
        // start before `BlocksV1RunLoop::start_run` checks `was_ever_sent`.
        let existing_pending = wf
            .blocks_v1_find_pending_sent_start(&work_key, &flow)
            .map_err(|e| RpcError::new(e.code, e.message))?;
        let req = existing_pending
            .as_ref()
            .and_then(|p| p.request_json.as_deref())
            .and_then(|raw| {
                serde_json::from_str::<tamma_brain_client::blocks_v1::RunsStartRequest>(raw).ok()
            })
            .unwrap_or_else(|| tamma_brain_client::blocks_v1::RunsStartRequest {
                run_id: existing_pending
                    .as_ref()
                    .map(|p| p.run_id.clone())
                    .unwrap_or(run_id),
                computer,
                flow,
                inputs,
            });
        let effective_run_id = req.run_id.clone();
        // W8: persist local-only `project_id` and `run_folder` outside server-bound `inputs`.
        if local_project_id.is_some() || local_run_folder.is_some() {
            wf.blocks_v1_save_run_local_meta(
                &effective_run_id,
                local_project_id.as_deref(),
                local_run_folder.as_deref(),
            )
            .map_err(|e| RpcError::new(e.code, e.message))?;
        }
        let run_loop = shared_run_loop(state, wf.clone(), base_url)?;
        let outcome = run_loop
            .start_run(&req, &work_key)
            .await
            .map_err(|e| RpcError::new(ErrorCode::Internal, e))?;
        if matches!(
            outcome,
            crate::blocks_v1_loop::LoopTickOutcome::BlockReady { .. }
        ) {
            spawn_drive_tick(state.clone(), run_loop, wf, effective_run_id.clone());
        }
        return Ok(json!({
            "run_id": effective_run_id,
            "outcome": format!("{outcome:?}"),
        }));
    }
    let method_owned = method.to_owned();
    let params = raw.unwrap_or_else(|| json!({}));
    // U2: on Stop, cancel any live AI step IMMEDIATELY without waiting on SQLite or the run lock.
    if method == "blocks_v1.stop" {
        if let Some(run_id) = params.get("run_id").and_then(Value::as_str) {
            cancel_active_run_on_all_loops(state, run_id);
        }
    }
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
                    spawn_drive_tick(state.clone(), run_loop, wf_for_drive, run_id.to_owned());
                }
            }
        }
    }
    Ok(res)
}
