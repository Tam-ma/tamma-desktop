//! `brain.*` JSON-RPC methods (Wave 14C): the Tamma AI remote workflow Brain client.
//!
//! | Method | Purpose |
//! |---|---|
//! | `brain.status` | Mode (`free_basic_local` / `paid_tamma_ai`), URL, device id + thumbprint, sign-in |
//! | `brain.configure` | `{ tamma_ai_enabled?, brain_url? }` (https, or loopback http for dev) |
//! | `brain.auth.set_session` / `clear_session` | Store / remove the seat bearer (OS keychain only; never echoed) |
//! | `brain.auth.enroll_test_seat` | `{ enrollment_code, label? }` — sign an owner-made test seat in on this device with its one-time code (no browser; never echoed) |
//! | `brain.login.start` | `{ label? }` — browser sign-in (RFC 8628 device flow at the identity portal, or at the sign-in service it names) |
//! | `brain.login.status` / `cancel` | `{ login_id? }` — pending / completed / denied / expired / failed / cancelled |
//! | `brain.logout` | Revoke the refresh value at the portal (best effort) and remove the session |
//! | `brain.device.register` / `revoke` | Device-bound DPoP key enrolment and revocation |
//! | `brain.run.start` | Server-side `workflow_id` + issue context only (no custom workflows), plus `person: false` when nobody can answer a card |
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
//!
//! The seat sign-in and the device private key live only in the OS keychain (never a file).
//! When it is locked or unavailable, the methods that need them fail with
//! `DECISION.KEYCHAIN_UNAVAILABLE` ([`crate::CODE_KEYCHAIN_UNAVAILABLE`]) and write nothing;
//! `brain.status` reports `keychain_unavailable: true`.
//!
//! With `TAMMA_BORROWED_SEAT=1` in tammad's environment (an app using a copy of another
//! computer's sign-in), `brain.login.start`, `brain.auth.enroll_test_seat`, `brain.logout`, `brain.device.revoke` and
//! `brain.github.disconnect` fail with `BRAIN.BORROWED_SEAT` before any network I/O or local
//! change; `brain.status` reports `borrowed_seat: true`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::{BrainClientError, BrainService};
use tamma_core::ErrorCode;

use super::router::{params, ServerState};
use super::rpc::RpcError;
use super::transport::Peer;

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
        | BrainClientError::DeviceNotRegistered
        | BrainClientError::BorrowedSeat => ErrorCode::InvalidRequest,
        BrainClientError::Api { status: 409, .. } => ErrorCode::Conflict,
        BrainClientError::Api { status: 404, .. } => ErrorCode::NotFound,
        _ => ErrorCode::Internal,
    };
    // A locked or unavailable keychain has the daemon's one keychain code (`tamma` exit 14).
    let code = match &e {
        BrainClientError::KeychainUnavailable => crate::CODE_KEYCHAIN_UNAVAILABLE.to_owned(),
        _ => e.stable_code(),
    };
    let mut data = json!({"code": code});
    if let Some(s) = e.http_status() {
        data["status"] = json!(s);
    }
    if let Some(ms) = e.retry_after_ms() {
        data["retry_after_ms"] = json!(ms);
    }
    let message = match e.code() {
        Some(tamma_brain_client::protocol::ErrorCode::WorkflowNotAvailable) => {
            tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE_MESSAGE.to_owned()
        }
        _ => e.to_string(),
    };
    RpcError::new(kind, message).with_data(data)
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
    peer: &Peer,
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
        "brain.catalog" => {
            let p: CatalogParams = params(raw)?;
            brain.catalog_rpc(p.refresh.unwrap_or(false)).await
        }
        "brain.workflow_consent" => {
            params::<Empty>(raw)?;
            brain.accept_workflow_consent()
        }
        "brain.configure" => brain.configure_and_register(params(raw)?).await,
        "brain.auth.set_session" => brain.set_session(params(raw)?).await,
        "brain.auth.enroll_test_seat" => brain.enroll_test_seat(params(raw)?).await,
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
            let mut raw = raw.unwrap_or_else(|| json!({}));
            // `person: false`: nobody can answer a card for this run (unattended).
            let person = match raw.as_object_mut().and_then(|o| o.remove("person")) {
                None | Some(Value::Null) => true,
                Some(Value::Bool(b)) => b,
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        "person must be true or false",
                    ))
                }
            };
            let p: tamma_brain_client::RunStartParams = params(Some(raw.clone()))?;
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
            let cached_dc = cached_delivers_changes(&brain, p.workflow_id.trim());
            // Only delivering playbooks need a confirmed project test command before start.
            if cached_dc != Some(false) {
                if let Some(early) =
                    test_command_stage(state, peer, &brain, raw, person, p.wait).await?
                {
                    return Ok(early);
                }
            }
            start_brain_workflow_run(state, &brain, p, person, cached_dc).await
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
    // Hosted Lawh follows the Tamma account: a sign-out or account switch closes the live feed
    // and forgets the hosted workspace at once; a finished sign-in is picked up on the next poll.
    if let Some(h) = &state.lawh_hosted {
        match method {
            "brain.auth.set_session"
            | "brain.auth.enroll_test_seat"
            | "brain.auth.clear_session"
            | "brain.logout" => h.account_changed(),
            // Cheap (compares the account key): a sign-in that replaced the account without a
            // sign-out in between is caught on the next poll.
            "brain.login.status" | "brain.status" => h.check_account(),
            _ => {}
        }
    }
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
                    apply_brain_completion_verdict(run, check);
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

/// How long a run started without `wait` keeps waiting for the test command card before it
/// gives up (it then starts only when asked again).
const TEST_COMMAND_DEFERRED_START: Duration = Duration::from_secs(24 * 60 * 60);
const TEST_COMMAND_POLL: Duration = Duration::from_millis(500);

/// The folder a standalone run works in (found as its executor finds it) and its project id.
fn standalone_project(state: &ServerState) -> Option<(String, PathBuf)> {
    let folder = state.workspace_roots.first().cloned().or_else(|| {
        let threads = state.threads.as_ref()?;
        threads.sole_project_path().ok()?.map(PathBuf::from)
    })?;
    // The spelling config keys use (`config.set_local`, Desktop): on Windows a plain drive path,
    // not `\\?\C:\…`, or the person's confirmed test command is never found.
    let folder = tamma_core::paths::canonicalize(&folder).unwrap_or(folder);
    let project = state
        .threads
        .as_ref()
        .and_then(|t| t.project_folders().ok())
        .and_then(|rows| {
            rows.into_iter().find_map(|(id, _, path)| {
                (tamma_core::paths::canonicalize(&path).ok().as_deref() == Some(folder.as_path()))
                    .then_some(id)
            })
        })
        .unwrap_or_else(|| tamma_workflows::orc::DEFAULT_PROJECT.to_owned());
    Some((project, folder))
}

fn wf_error(e: tamma_workflows::WorkflowError) -> RpcError {
    RpcError::new(e.code, e.message)
}

/// Before a standalone run starts. `None`: the project has a confirmed test command (or no
/// folder or store to ask about), so the run starts. Otherwise the answer to return instead:
/// * declined, or nobody can answer (an agent caller, or `person: false`): not done, with
///   the failed check `test_command` (the CLI exits 8);
/// * asked, with `wait`: waits here for the person's answer, then starts or ends not done;
/// * asked, without `wait`: `awaiting_test_command` with the card's task id, and the run
///   starts once the person confirms.
async fn test_command_stage(
    state: &Arc<ServerState>,
    peer: &Peer,
    brain: &Arc<BrainService>,
    raw: Value,
    person: bool,
    wait: bool,
) -> Result<Option<Value>, RpcError> {
    use tamma_workflows::test_command::TestCommandState;
    let Some(workflows) = state.workflows.clone() else {
        return Ok(None);
    };
    if !workflows.has_test_command_store() {
        return Ok(None);
    }
    let Some((project, folder)) = standalone_project(state) else {
        // No folder to ask about (several projects, none chosen): the run reports that itself,
        // unless nobody could ever confirm a command for it, when it ends not done here.
        if !person || super::governance::peer_is_agent(state, peer).await {
            return workflows
                .test_command_not_done(tamma_workflows::orc::DEFAULT_PROJECT, None)
                .map(Some)
                .map_err(wf_error);
        }
        return Ok(None);
    };
    match workflows.test_command_answer(&folder).map_err(wf_error)? {
        Some(TestCommandState::Confirmed(_)) => return Ok(None),
        Some(_) => {
            return workflows
                .test_command_not_done(&project, None)
                .map(Some)
                .map_err(wf_error)
        }
        None => {}
    }
    // Only a person answers this card: an agent's run (or one nobody attends) ends not done.
    if !person {
        return workflows
            .test_command_not_done(&project, None)
            .map(Some)
            .map_err(wf_error);
    }
    let agent = super::governance::peer_is_agent(state, peer).await;
    let task_id = match workflows
        .test_command_stage(&project, &folder)
        .map_err(wf_error)?
    {
        TestCommandState::Confirmed(_) => return Ok(None),
        TestCommandState::Declined => {
            return workflows
                .test_command_not_done(&project, None)
                .map(Some)
                .map_err(wf_error)
        }
        TestCommandState::Asked { task_id, .. } => task_id,
    };
    if agent {
        return workflows
            .test_command_not_done(&project, Some(&task_id))
            .map(Some)
            .map_err(wf_error);
    }
    if wait {
        return match wait_for_answer(&workflows, &folder, None).await? {
            Some(TestCommandState::Confirmed(_)) => Ok(None),
            _ => workflows
                .test_command_not_done(&project, Some(&task_id))
                .map(Some)
                .map_err(wf_error),
        };
    }
    let (brain, deferred_workflows, deferred_state) =
        (brain.clone(), workflows.clone(), state.clone());
    let deferred_folder = folder.clone();
    tokio::spawn(async move {
        let answer = wait_for_answer(
            &deferred_workflows,
            &deferred_folder,
            Some(TEST_COMMAND_DEFERRED_START),
        )
        .await;
        if !matches!(answer, Ok(Some(TestCommandState::Confirmed(_)))) {
            return;
        }
        let Ok(p) = serde_json::from_value::<tamma_brain_client::RunStartParams>(raw) else {
            return;
        };
        let cached_dc = cached_delivers_changes(&brain, p.workflow_id.trim());
        if let Err(e) =
            start_brain_workflow_run(&deferred_state, &brain, p, person, cached_dc).await
        {
            tracing::warn!(code = %e.stable_code(), "a Tamma AI run waiting on its test command could not start");
        }
    });
    Ok(Some(json!({
        "status": "awaiting_test_command",
        "run_id": Value::Null,
        "test_command": {"task_id": task_id},
        "message": "Tamma asks which command checks work in this project. The run starts once you confirm it.",
    })))
}

/// Waits until the project's test command is answered (or `limit` passes: `None`).
async fn wait_for_answer(
    workflows: &tamma_workflows::Workflows,
    folder: &std::path::Path,
    limit: Option<Duration>,
) -> Result<Option<tamma_workflows::test_command::TestCommandState>, RpcError> {
    let started = tokio::time::Instant::now();
    loop {
        if let Some(answer) = workflows.test_command_answer(folder).map_err(wf_error)? {
            return Ok(Some(answer));
        }
        if limit.is_some_and(|l| started.elapsed() >= l) {
            return Ok(None);
        }
        tokio::time::sleep(TEST_COMMAND_POLL).await;
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogParams {
    #[serde(default)]
    refresh: Option<bool>,
}

fn cached_delivers_changes(brain: &BrainService, workflow_id: &str) -> Option<bool> {
    brain
        .cached_workflow_catalog()
        .ok()
        .flatten()
        .and_then(|c| c.workflows.into_iter().find(|e| e.id == workflow_id))
        .map(|e| e.delivers_changes)
}

/// Starts a `brain.run.start` request as a real `tamma-ai.<playbook>` workflow row so every
/// playbook run gets managed worktree isolation, local step outputs, and standard completion
/// checks (no standalone workflow-less runs).
async fn start_brain_workflow_run(
    state: &Arc<ServerState>,
    brain: &Arc<BrainService>,
    p: tamma_brain_client::RunStartParams,
    person: bool,
    cached_dc: Option<bool>,
) -> tamma_brain_client::BrainResult<Value> {
    let Some(workflows) = state.workflows.clone() else {
        return brain.run_start(p).await;
    };
    let playbook = p.workflow_id.trim().to_owned();
    if !tamma_workflows::engine::is_valid_cloud_playbook_id(&playbook) {
        return Err(BrainClientError::Invalid(
            "workflow_id must be a server-side playbook id (1-128 of A-Z a-z 0-9 - _ . :)".into(),
        ));
    }
    let (project_id, repo_path) = match standalone_project(state) {
        Some((proj, folder)) => (proj, Some(folder)),
        None => (tamma_workflows::orc::DEFAULT_PROJECT.to_owned(), None),
    };
    let brief = match p
        .issue
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(summary) => format!("{}\n\n{summary}", p.issue.title.trim()),
        None => p.issue.title.trim().to_owned(),
    };
    let wf = workflows
        .create_cloud_workflow_for_brain_run(tamma_workflows::engine::BrainWorkflowStart {
            playbook: &playbook,
            project_id: &project_id,
            repo_path: repo_path.as_deref(),
            brief: &brief,
            person,
            client_request_id: p.client_request_id.as_deref(),
            delivers_changes_hint: cached_dc,
        })
        .map_err(|e| BrainClientError::Local(e.message))?;
    let exec = Arc::new(crate::brain_exec::DaemonExecutor::new(
        state.providers.clone(),
        repo_path,
        Arc::downgrade(&workflows),
        Some(wf.clone()),
        state.agent_pids.clone(),
    ));
    let wf_id = wf.workflow_id.clone();
    let wf_for_start = workflows.clone();
    let wf_id_start = wf_id.clone();
    let playbook_start = playbook.clone();
    let on_started = Arc::new(move |run_id: &str, started_dc: Option<bool>| {
        let effective_dc = started_dc.or(cached_dc).unwrap_or(true);
        if let Err(e) = wf_for_start.bind_cloud_workflow_run(
            &wf_id_start,
            &playbook_start,
            run_id,
            effective_dc,
        ) {
            tracing::warn!(error = %e, "could not bind brain run to workflow row");
        }
    });
    let wf_for_finish = workflows.clone();
    let wf_id_finish = wf_id.clone();
    let playbook_finish = playbook.clone();
    let on_finish = Arc::new(move |run_id: &str, status: &str| {
        if let Err(e) =
            wf_for_finish.finish_cloud_workflow_run(&wf_id_finish, &playbook_finish, run_id, status)
        {
            tracing::warn!(error = %e, "could not finalize brain workflow run");
        }
    });
    let mut out = match brain
        .run_in_workflow(p, exec, Some(on_started), Some(on_finish))
        .await
    {
        Ok(v) => v,
        Err(e) => {
            let _ = workflows.fail_unbound_cloud_workflow(&wf_id, &playbook);
            return Err(e);
        }
    };
    out["local_workflow_id"] = json!(wf_id);
    Ok(out)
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

/// Annotate a cloud run payload with Tamma's recorded completion check.
/// Both `all_done` and `done_with_outside_checks` keep a completed run `completed`;
/// any non-completed verdict turns a server-completed run into `not_done`.
fn apply_brain_completion_verdict(run: &mut Value, check: Value) {
    let completed_verdict = matches!(
        check["verdict"].as_str(),
        Some("all_done" | "done_with_outside_checks")
    );
    if run["status"] == "completed" && !completed_verdict {
        run["server_status"] = json!("completed");
        run["status"] = json!("not_done");
    }
    run["completion_check"] = check;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brain_completion_verdict_treats_done_with_outside_checks_as_completed() {
        let mut outside_run = json!({"run_id": "r1", "status": "completed"});
        let outside_check = json!({
            "verdict": "done_with_outside_checks",
            "cannot_check_here": [{
                "text": "Verify an in-place refresh in a subscribed calendar",
                "dependency": "subscribed calendar",
                "limitation": "not_installed",
                "reason": "Requires a real third-party calendar app"
            }]
        });
        apply_brain_completion_verdict(&mut outside_run, outside_check.clone());
        assert_eq!(outside_run["status"], "completed", "{outside_run}");
        assert!(outside_run.get("server_status").is_none());
        assert_eq!(outside_run["completion_check"], outside_check);

        let mut all_done_run = json!({"run_id": "r2", "status": "completed"});
        apply_brain_completion_verdict(&mut all_done_run, json!({"verdict": "all_done"}));
        assert_eq!(all_done_run["status"], "completed", "{all_done_run}");

        let mut unfinished_run = json!({"run_id": "r3", "status": "completed"});
        apply_brain_completion_verdict(&mut unfinished_run, json!({"verdict": "not_finished"}));
        assert_eq!(unfinished_run["status"], "not_done", "{unfinished_run}");
        assert_eq!(unfinished_run["server_status"], "completed");
    }

    #[test]
    fn rpc_error_maps_workflow_not_available_409_to_conflict_with_plain_copy() {
        let err = rpc_error(BrainClientError::Api {
            status: 409,
            code: Some(tamma_brain_client::protocol::ErrorCode::WorkflowNotAvailable),
            message: "internal server hold details must not leak".into(),
            retry_after_ms: None,
        });
        assert_eq!(err.kind(), Some(ErrorCode::Conflict));
        assert_eq!(err.message, "This flow is not available yet.");
        let data = err.data.expect("structured error data");
        assert_eq!(data["code"], "WORKFLOW.NOT_AVAILABLE");
        assert_eq!(data["status"], 409);
    }
}
