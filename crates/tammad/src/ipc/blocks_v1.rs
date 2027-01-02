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

/// Dynamic per-request auth provider backed by `BrainService` (U7 & BB9): on EVERY send, reads
/// the live signed-in identity, verifies it matches `expected_account` (when set), takes the
/// token of that exact identity in one step, and signs a fresh `(method, path)`-bound DPoP proof.
/// No identity or identity mismatch returns `None` (no send).
struct BrainDynamicAuth(Arc<tamma_brain_client::BrainService>);

impl DynamicRequestAuth for BrainDynamicAuth {
    fn auth_headers<'a>(&'a self, method: &'a str, path: &'a str) -> AuthHeadersFuture<'a> {
        self.auth_headers_for_account(method, path, None)
    }

    fn auth_headers_for_account<'a>(
        &'a self,
        method: &'a str,
        path: &'a str,
        expected_account: Option<&'a str>,
    ) -> AuthHeadersFuture<'a> {
        Box::pin(async move {
            let identity = self.0.signed_in_identity()?;
            if expected_account.is_some_and(|exp| exp != identity) {
                return None;
            }
            let bearer = self.0.seat_bearer().await.ok()?;
            // Verify the returned bearer token's own subject matches both the live identity and
            // `expected_account` so even an A->B->A account switch across the await can never
            // attach another account's bearer token.
            let token_subject =
                tamma_brain_client::device::unverified_seat_subject(bearer.as_str())?;
            if token_subject != identity || expected_account.is_some_and(|exp| exp != token_subject)
            {
                return None;
            }
            let device = self.0.device().ok()?;
            let identity_after = self.0.signed_in_identity()?;
            if identity_after != identity
                || expected_account.is_some_and(|exp| exp != identity_after)
            {
                return None;
            }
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

    fn signed_in_identity(&self) -> Option<String> {
        self.0.signed_in_identity()
    }

    fn on_unauthorized<'a>(
        &'a self,
        failed_bearer: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .renew_seat_after_unauthorized(failed_bearer)
                .await
                .unwrap_or(false)
        })
    }
}

/// Validates a single string (value or object key) in `inputs` so no local filesystem paths
/// (Unix absolute, Windows drive, or UNC — leading or embedded) and no configured private values
/// can ever be sent to the server, while allowing normal URLs (`https://...`) and relative names
/// (Y12).
fn validate_start_str_no_paths_or_secrets(
    s: &str,
    run_folder: Option<&str>,
    private_values: &[String],
) -> Result<(), String> {
    if let Some(rf) = run_folder.filter(|r| !r.trim().is_empty()) {
        if s.contains(rf) {
            return Err("Flow inputs may not contain the local project folder path.".to_owned());
        }
    }
    let has_local_path = s
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | '=' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}'
                )
        })
        .any(|tok| {
            let t = tok.trim();
            if t.is_empty() {
                return false;
            }
            let lower = t.to_ascii_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("mailto:")
                || lower.starts_with("git://")
                || lower.starts_with("ssh://")
            {
                return false;
            }
            // Check the token itself AND any non-URL `prefix:<rest>` suffix (e.g.
            // `path:/srv/private/repo` or `dir:C:\repo`).
            let check_candidate = |c: &str| -> bool {
                // Unix absolute path (any non-root `/...` including non-ASCII or `@` names).
                let is_unix_abs = c.starts_with('/') && c.len() > 1 && !c[1..].starts_with('/');
                // Windows UNC path (e.g. `\\server\share\repo`).
                let is_unc = c.starts_with("\\\\") && c[2..].contains('\\');
                // Windows drive path at candidate start (e.g. `C:\repo` or `D:/repo`).
                let b = c.as_bytes();
                let is_win_drive = b.len() >= 3
                    && b[0].is_ascii_alphabetic()
                    && b[1] == b':'
                    && matches!(b[2], b'\\' | b'/');
                is_unix_abs || is_unc || is_win_drive
            };
            if check_candidate(t) {
                return true;
            }
            if let Some((_, rest)) = t.split_once(':') {
                return check_candidate(rest);
            }
            false
        });
    if has_local_path {
        return Err("Flow inputs may not contain a local filesystem path.".to_owned());
    }
    for pv in private_values {
        if !pv.is_empty() && s.contains(pv.as_str()) {
            return Err(
                "Flow inputs contain a private value that cannot be sent to the server.".to_owned(),
            );
        }
    }
    let cleaned = tamma_workflows::blocks_v1::safety::scan_and_clean(s, private_values)
        .map_err(|_| "Flow inputs contain content that cannot be cleaned safely.".to_owned())?;
    if cleaned.redacted_count > 0 {
        return Err(
            "Flow inputs contain a private value that cannot be sent to the server.".to_owned(),
        );
    }
    Ok(())
}

/// Recursively verifies that `inputs` contains no local filesystem paths (including `run_folder`)
/// and no configured private values in either keys or values before `POST /v1/runs/start` (Y12 / W8).
fn validate_start_inputs_no_paths_or_secrets(
    val: &Value,
    run_folder: Option<&str>,
    private_values: &[String],
) -> Result<(), String> {
    match val {
        Value::String(s) => validate_start_str_no_paths_or_secrets(s, run_folder, private_values),
        Value::Array(arr) => {
            for item in arr {
                validate_start_inputs_no_paths_or_secrets(item, run_folder, private_values)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, v) in map {
                validate_start_str_no_paths_or_secrets(k, run_folder, private_values)?;
                validate_start_inputs_no_paths_or_secrets(v, run_folder, private_values)?;
            }
            Ok(())
        }
        _ => Ok(()),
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
            | "blocks_v1.report_seen"
            | "blocks_v1.late_no"
            | "blocks_v1.check_text"
            | "blocks_v1.open_card"
            | "blocks_v1.project_who_checks_get"
            | "blocks_v1.project_who_checks_set"
    )
}

fn shared_run_loop_with_piece(
    state: &Arc<ServerState>,
    wf: Arc<tamma_workflows::Workflows>,
    base_url: String,
    piece: u32,
) -> Result<Arc<crate::blocks_v1_loop::BlocksV1RunLoop>, RpcError> {
    let active_account = state.brain.as_ref().and_then(|b| b.signed_in_identity());
    let mut map = state
        .blocks_v1_loops
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = map.get(&base_url) {
        existing.set_active_account_id(active_account);
        return Ok(existing.clone());
    }
    let mut client =
        tamma_brain_client::blocks_v1::BlocksV1Client::new(base_url.clone(), None, piece)
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    if let Some(brain) = state.brain.clone() {
        client = client.with_auth(RequestAuth {
            bearer_token: None,
            dpop_signer: None,
            dynamic_auth: Some(Arc::new(BrainDynamicAuth(brain))),
        });
    }
    let run_loop = Arc::new(crate::blocks_v1_loop::BlocksV1RunLoop::with_piece(
        wf, client, piece,
    ));
    run_loop.set_active_account_id(active_account);
    map.insert(base_url, run_loop.clone());
    Ok(run_loop)
}

/// Runs one caretaker sweep across all unresolved starts and open runs for `piece`.
///
/// Called by [`spawn_caretaker`] on every sweep interval and by full-stack integration tests.
pub async fn caretaker_sweep_once_with_piece(
    state: &Arc<ServerState>,
    piece: u32,
) -> Vec<(String, crate::blocks_v1_loop::LoopTickOutcome)> {
    let (Some(wf), Some(base_url)) = (
        state.workflows.clone(),
        state
            .brain
            .as_ref()
            .and_then(|b| b.store().settings().ok().map(|s| s.brain_url)),
    ) else {
        return Vec::new();
    };
    let Ok(run_loop) = shared_run_loop_with_piece(state, wf.clone(), base_url, piece) else {
        return Vec::new();
    };
    run_loop
        .drive_open_runs_once(|run_id| {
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
        })
        .await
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
            let results = tokio::select! {
                () = state.shutdown.cancelled() => break,
                res = caretaker_sweep_once_with_piece(&state, SUPPORTED_BLOCKS_V1_PIECE) => res,
            };
            let any_retry_later = results.iter().any(|(_, o)| {
                matches!(o, crate::blocks_v1_loop::LoopTickOutcome::RetryLater { .. })
            });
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
                    let loops: Vec<Arc<crate::blocks_v1_loop::BlocksV1RunLoop>> = state
                        .blocks_v1_loops
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .values()
                        .cloned()
                        .collect();
                    for lp in loops {
                        lp.clear_retry_deadlines();
                    }
                }
                () = tokio::time::sleep(wait_dur) => {}
            }
        }
    });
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
        if let Some(hub) = state.providers.as_ref() {
            crate::blocks_v1_executor::ensure_verified_program_trials_recorded(&wf, hub);
        }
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
    dispatch_with_piece(state, method, raw, SUPPORTED_BLOCKS_V1_PIECE, true).await
}

/// Dispatches a `blocks_v1.*` IPC method with an explicit `piece` gate and background-tick toggle.
///
/// Production IPC always calls [`dispatch`] (which passes `SUPPORTED_BLOCKS_V1_PIECE` and
/// `spawn_bg = true`). Full-stack integration tests pass `piece = 1` while the release switch
/// remains `0`, and may set `spawn_bg = false` to step deterministically via
/// [`caretaker_sweep_once_with_piece`].
pub async fn dispatch_with_piece(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
    piece: u32,
    spawn_bg: bool,
) -> Result<Value, RpcError> {
    if method == "blocks_v1.status" {
        return Ok(json!({
            "form": FORM_NAME,
            "form_version": FORM_VERSION,
            "supported_piece": piece,
            "enabled": is_piece_enabled(piece),
        }));
    }
    if method == "blocks_v1.start" && !is_piece_enabled(piece) {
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
        let computer = match params
            .get("computer")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(c) => {
                uuid::Uuid::parse_str(c).map_err(|_| {
                    RpcError::new(
                        ErrorCode::InvalidRequest,
                        "invalid `computer`: must be a UUID",
                    )
                })?;
                c.to_owned()
            }
            None => wf
                .blocks_v1_computer_id()
                .map_err(|e| RpcError::new(e.code, e.message))?,
        };
        let run_id = params
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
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
            crate::blocks_v1_loop::extract_and_strip_local_meta(&params, &mut inputs);
        // Y12 / W8: verify ALL of `inputs` (including nested values) before sending `/runs/start`
        // so no local paths or private values can ever leave this computer.
        let daemon_privs = wf.blocks_v1_private_values();
        validate_start_inputs_no_paths_or_secrets(
            &inputs,
            local_run_folder.as_deref(),
            &daemon_privs,
        )
        .map_err(|msg| RpcError::new(ErrorCode::InvalidRequest, msg))?;
        // X6: always send the seat token ONLY to the Brain server configured in `state.brain`
        // (never accept a caller-supplied `server_url` override).
        let base_url = state
            .brain
            .as_ref()
            .and_then(|b| b.store().settings().ok().map(|s| s.brain_url))
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::InvalidRequest,
                    "Tamma AI server is not configured for blocks.v1",
                )
            })?;
        // U6, Z5 & BB10: starting while signed out is refused with a clear sentence; when signed
        // in, read-only lookup for an existing pending start is scoped to the live signed-in
        // account so another account's pending start never blocks or is adopted.
        let signed_in_account = state.brain.as_ref().and_then(|b| b.signed_in_identity());
        if signed_in_account.is_none() {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                "Sign in to Tamma before starting a flow.",
            ));
        }
        let existing_pending = wf
            .blocks_v1_find_pending_sent_start_for_account(
                &work_key,
                &flow,
                signed_in_account.as_deref(),
            )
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
        let run_loop = shared_run_loop_with_piece(state, wf.clone(), base_url, piece)?;
        let outcome = run_loop
            .start_run(&req, &work_key)
            .await
            .map_err(|e| RpcError::new(ErrorCode::Internal, e))?;
        if spawn_bg
            && matches!(
                outcome,
                crate::blocks_v1_loop::LoopTickOutcome::BlockReady { .. }
            )
        {
            spawn_drive_tick(state.clone(), run_loop, wf, effective_run_id.clone());
        }
        return Ok(json!({
            "run_id": effective_run_id,
            "outcome": format!("{outcome:?}"),
        }));
    }
    let method_owned = method.to_owned();
    let params = raw.unwrap_or_else(|| json!({}));
    let cancel_run_id = if matches!(method, "blocks_v1.stop" | "blocks_v1.late_no") {
        params
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    } else {
        None
    };
    let wf_for_drive = wf.clone();
    let signed_in_account = state.brain.as_ref().and_then(|b| b.signed_in_identity());
    // Z10: for `blocks_v1.stop`, preserve W7 ("save first, then cancel") on the normal fast path,
    // but NEVER let a slow or failing save prevent cancelling a live AI — if saving times out or
    // fails, cancel the active AI immediately and retry saving Stop so Stop always stops.
    let res = if method == "blocks_v1.stop" {
        let stop_run_id = cancel_run_id.clone();
        let wf_save = wf.clone();
        let params_save = params.clone();
        let mut save_handle =
            tokio::task::spawn_blocking(move || wf_save.blocks_v1_stop(params_save));
        let first_outcome =
            tokio::time::timeout(std::time::Duration::from_millis(750), &mut save_handle).await;
        let res_result: Result<Value, RpcError> = match first_outcome {
            Ok(Ok(Ok(v))) => {
                if let Some(ref rid) = stop_run_id {
                    cancel_active_run_on_all_loops(state, rid);
                }
                Ok(v)
            }
            Ok(Ok(Err(e))) => {
                if let Some(ref rid) = stop_run_id {
                    cancel_active_run_on_all_loops(state, rid);
                }
                // Retry saving Stop after cancelling the AI.
                let last_err = RpcError::new(e.code, e.message);
                let mut saved: Option<Value> = None;
                for _ in 0..2 {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    let wf_retry = wf.clone();
                    let params_retry = params.clone();
                    if let Ok(Ok(v)) =
                        tokio::task::spawn_blocking(move || wf_retry.blocks_v1_stop(params_retry))
                            .await
                    {
                        saved = Some(v);
                        break;
                    }
                }
                saved.ok_or(last_err)
            }
            Ok(Err(join_err)) => {
                if let Some(ref rid) = stop_run_id {
                    cancel_active_run_on_all_loops(state, rid);
                }
                Err(RpcError::new(
                    ErrorCode::Internal,
                    format!("blocks_v1 stop worker failed: {join_err}"),
                ))
            }
            Err(_elapsed) => {
                // Save is slow: cancel the live AI immediately, then finish awaiting/retrying save.
                if let Some(ref rid) = stop_run_id {
                    cancel_active_run_on_all_loops(state, rid);
                }
                match save_handle.await {
                    Ok(Ok(v)) => Ok(v),
                    Ok(Err(e)) => {
                        let mut saved: Option<Value> = None;
                        for _ in 0..2 {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            let wf_retry = wf.clone();
                            let params_retry = params.clone();
                            if let Ok(Ok(v)) = tokio::task::spawn_blocking(move || {
                                wf_retry.blocks_v1_stop(params_retry)
                            })
                            .await
                            {
                                saved = Some(v);
                                break;
                            }
                        }
                        saved.ok_or_else(|| RpcError::new(e.code, e.message))
                    }
                    Err(join_err) => Err(RpcError::new(
                        ErrorCode::Internal,
                        format!("blocks_v1 stop worker failed: {join_err}"),
                    )),
                }
            }
        };
        res_result?
    } else {
        // W7: persist Late-No in SQLite FIRST, then cancel any live AI step so no in-flight tick
        // can read the old state and launch an AI after cancellation.
        let r = tokio::task::spawn_blocking(move || match method_owned.as_str() {
            "blocks_v1.start" => wf.blocks_v1_start(params),
            "blocks_v1.answer" => wf.blocks_v1_answer(params),
            "blocks_v1.message" => wf.blocks_v1_message(params),
            "blocks_v1.list" => wf.blocks_v1_list(signed_in_account.as_deref()),
            "blocks_v1.report" => wf.blocks_v1_report(params),
            "blocks_v1.report_seen" => wf.blocks_v1_report_seen(params),
            "blocks_v1.late_no" => wf.blocks_v1_late_no(params),
            "blocks_v1.check_text" => wf.blocks_v1_check_text(params),
            "blocks_v1.open_card" => wf.blocks_v1_get_open_card(params),
            "blocks_v1.project_who_checks_get" => wf.blocks_v1_project_who_checks_get(params),
            "blocks_v1.project_who_checks_set" => wf.blocks_v1_project_who_checks_set(params),
            _ => Err(tamma_workflows::WorkflowError::invalid(
                "unknown blocks_v1 method",
            )),
        })
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, format!("blocks_v1 worker failed: {e}")))?
        .map_err(|e| RpcError::new(e.code, e.message))?;

        if let Some(run_id) = cancel_run_id {
            // W7 & Z2: for `blocks_v1.late_no` cancel ONLY when the step was directly reverted
            // (`reverted_to_question_with_no`), NEVER on `held_for_person_decision` because the
            // card offers "Let it finish".
            if matches!(
                r.get("outcome").and_then(Value::as_str),
                Some("reverted_to_question_with_no")
            ) {
                cancel_active_run_on_all_loops(state, &run_id);
            }
        } else if method == "blocks_v1.answer" {
            // Z2: cancel active AI when the person explicitly chooses "Stop it" on a `late_no`
            // card or "End the run" on any app card.
            if matches!(
                r.get("action").and_then(Value::as_str),
                Some("stop_it" | "end_the_run")
            ) {
                if let Some(run_id) = r.get("run_id").and_then(Value::as_str) {
                    cancel_active_run_on_all_loops(state, run_id);
                }
            }
        }
        r
    };

    // When `piece >= 1` and `spawn_bg` is enabled, wake the shared run loop after person answers,
    // messages (W6), stop, or late-no so the run continues driving automatically.
    if spawn_bg
        && is_piece_enabled(piece)
        && matches!(
            method,
            "blocks_v1.answer" | "blocks_v1.message" | "blocks_v1.stop" | "blocks_v1.late_no"
        )
    {
        if let Some(run_id) = res.get("run_id").and_then(Value::as_str) {
            if let Some(base_url) = state
                .brain
                .as_ref()
                .and_then(|b| b.store().settings().ok().map(|s| s.brain_url))
            {
                if let Ok(run_loop) =
                    shared_run_loop_with_piece(state, wf_for_drive.clone(), base_url, piece)
                {
                    spawn_drive_tick(state.clone(), run_loop, wf_for_drive, run_id.to_owned());
                }
            }
        }
    }
    Ok(res)
}
