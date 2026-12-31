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
//! | `brain.run.respond` | `{ run_id, wait_id, choice, answered_by, answer? }`: answer one (sent to `/v1/workflows/respond` only) |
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
        BrainClientError::Api {
            status: 409 | 422 | 426,
            ..
        } => ErrorCode::Conflict,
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
    let message = if e.is_update_required() {
        tamma_brain_client::error::CLIENT_UPDATE_REQUIRED_MESSAGE.to_owned()
    } else {
        match e.code() {
            Some(tamma_brain_client::protocol::ErrorCode::WorkflowNotAvailable) => {
                tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE_MESSAGE.to_owned()
            }
            _ => e.to_string(),
        }
    };
    RpcError::new(kind, message).with_data(data)
}

/// Whether `method`, answered `answer`, signed this computer in to Tamma AI: a session set, a
/// test seat enrolled, or a browser sign-in whose status says it completed. A sign-in still
/// pending, polled every second or two, is not one.
fn signed_in(method: &str, answer: &Value) -> bool {
    match method {
        "brain.auth.set_session" | "brain.auth.enroll_test_seat" => true,
        "brain.login.status" => answer["status"] == "completed",
        _ => false,
    }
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
            if p.workflow_id.trim() != tamma_brain_client::triage::DESKTOP_TRIAGE_WORKFLOW_ID {
                if let Some(labels) = p.issue.labels.as_deref() {
                    tamma_brain_client::devruns::check_unsupported_start_labels(labels)
                        .map_err(rpc_error)?;
                }
            }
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
            // Tamma AI's own checks first; then its steps run on the accounts, using the cached
            // catalog entry's canonical roles when known (else the baseline Tamma AI roles).
            brain.check_can_run().map_err(rpc_error)?;
            let catalog_roles = cached_catalog_roles(&brain, p.workflow_id.trim());
            let role_refs: Vec<&str> = match &catalog_roles {
                Some(roles) => roles.iter().map(String::as_str).collect(),
                None => tamma_providers::roles::TAMMA_AI_ROUTING_ROLES.to_vec(),
            };
            super::providers::require_ready_for(state, None, &role_refs)?;
            let cached_dc = cached_delivers_changes(&brain, p.workflow_id.trim());
            let pinned_project = standalone_project(state);
            // Only delivering playbooks need repository confirmation and a test command before start.
            let mut expected_repo: Option<String> = None;
            let mut run_local_only = false;
            if cached_dc != Some(false) {
                match repo_confirm_stage(
                    state,
                    peer,
                    &brain,
                    raw.clone(),
                    person,
                    p.wait,
                    pinned_project.clone(),
                )
                .await?
                {
                    RepoConfirmGateOutcome::Early(early) => return Ok(early),
                    RepoConfirmGateOutcome::Proceed {
                        expected_repo: er,
                        local_only: lo,
                    } => {
                        expected_repo = er;
                        run_local_only = lo;
                    }
                }
                if let Some(early) = test_command_stage(
                    state,
                    peer,
                    &brain,
                    raw.clone(),
                    person,
                    p.wait,
                    pinned_project.clone(),
                    expected_repo.clone(),
                    run_local_only,
                )
                .await?
                {
                    return Ok(early);
                }
                revalidate_pinned_start(
                    state,
                    &pinned_project,
                    expected_repo.as_deref(),
                    run_local_only,
                )?;
            }
            match start_brain_workflow_run_opts(
                state,
                &brain,
                p,
                person,
                cached_dc,
                pinned_project.clone(),
                expected_repo.clone(),
                run_local_only,
            )
            .await
            {
                Ok(v) => Ok(v),
                Err(BrainClientError::Local(msg))
                    if msg == "TEST_COMMAND.REQUIRED" || msg == "REPO_CONFIRM.REQUIRED" =>
                {
                    // Server pinned `delivers_changes: true` even though cached catalog said
                    // `false` (or confirmation became unavailable); pre-drive gate cancelled
                    // the start before directive 1. Enforce BOTH repository confirmation and
                    // test-command confirmation on the original pinned project before retrying.
                    let wait_flag = raw["wait"].as_bool().unwrap_or(false);
                    if expected_repo.is_none() && !run_local_only {
                        match repo_confirm_stage(
                            state,
                            peer,
                            &brain,
                            raw.clone(),
                            person,
                            wait_flag,
                            pinned_project.clone(),
                        )
                        .await?
                        {
                            RepoConfirmGateOutcome::Early(early) => return Ok(early),
                            RepoConfirmGateOutcome::Proceed {
                                expected_repo: er,
                                local_only: lo,
                            } => {
                                expected_repo = er;
                                run_local_only = lo;
                            }
                        }
                    }
                    if let Some(early) = test_command_stage(
                        state,
                        peer,
                        &brain,
                        raw.clone(),
                        person,
                        wait_flag,
                        pinned_project.clone(),
                        expected_repo.clone(),
                        run_local_only,
                    )
                    .await?
                    {
                        return Ok(early);
                    }
                    revalidate_pinned_start(
                        state,
                        &pinned_project,
                        expected_repo.as_deref(),
                        run_local_only,
                    )?;
                    // The person confirmed the test command while waiting; retry with preserved
                    // pinned project and local-only choice.
                    let retry_p: tamma_brain_client::RunStartParams = params(Some(raw))?;
                    start_brain_workflow_run_opts(
                        state,
                        &brain,
                        retry_p,
                        person,
                        Some(true),
                        pinned_project,
                        expected_repo,
                        run_local_only,
                    )
                    .await
                }
                Err(e) => Err(e),
            }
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
    // Signed in: work waiting for a debug or coding flow this computer's flow store turned off
    // may now start its run on Tamma AI, where that store has no say (#1116). Checked off the
    // async threads; the drive of each run checks again.
    if r.as_ref().is_ok_and(|answer| signed_in(method, answer)) {
        // A connection back: the flow store is checked at once too.
        state.flow_store_connected.notify_one();
        state.blocks_v1_connected.notify_one();
        if let Some(w) = state.workflows.clone() {
            drop(tokio::task::spawn_blocking(move || {
                if let Err(e) = w.resume_flow_off_waits() {
                    tracing::warn!(
                        code = e.stable_code(),
                        "work waiting on a turned-off flow was not checked"
                    );
                }
            }));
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
                } else if run["status"] == "completed" {
                    // Local verification is still running or failed to persist; never report
                    // `completed` before a durable local completion verdict exists.
                    run["server_status"] = json!("completed");
                    run["status"] = json!("verifying");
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

/// Re-validates the pinned project identity and live `origin` immediately before calling
/// `POST /v1/workflows/start`, preventing a stale start if the active project or `origin`
/// changed (including a project that initially had no remote acquiring one) while waiting
/// on confirmation cards.
fn revalidate_pinned_start(
    state: &Arc<ServerState>,
    pinned_project: &Option<(String, PathBuf)>,
    expected_repo: Option<&str>,
    run_local_only: bool,
) -> Result<(), RpcError> {
    use tamma_workflows::ports::PushTargetCheck;
    let Some((project, folder)) = pinned_project.as_ref() else {
        if expected_repo.is_some() || run_local_only {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "The project context changed while waiting for confirmation. Please start the run again.",
            )
            .with_data(json!({"code": "REPO_CONFIRM.MISMATCH"})));
        }
        return Ok(());
    };
    let current_project = standalone_project(state);
    if current_project.as_ref() != Some(&(project.clone(), folder.clone())) {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "The active project changed while waiting for confirmation. Please start the run again.",
        )
        .with_data(json!({"code": "REPO_CONFIRM.MISMATCH"})));
    }
    if run_local_only {
        return Ok(());
    }
    let Some(workflows) = state.workflows.as_ref() else {
        return Ok(());
    };
    match workflows
        .check_push_target(project, folder)
        .map_err(wf_error)?
    {
        PushTargetCheck::Confirmed(live_slug)
            if expected_repo.is_some_and(|exp| live_slug.eq_ignore_ascii_case(exp)) =>
        {
            Ok(())
        }
        PushTargetCheck::NoTarget if expected_repo.is_none() => Ok(()),
        _ => Err(RpcError::new(
            ErrorCode::Conflict,
            "This project's repository or confirmation changed while waiting. Please start the run again.",
        )
        .with_data(json!({"code": "REPO_CONFIRM.MISMATCH"}))),
    }
}

enum RepoConfirmGateOutcome {
    Early(Value),
    Proceed {
        expected_repo: Option<String>,
        local_only: bool,
    },
}

/// Pre-start repository confirmation gate for delivering Tamma AI runs: asks BEFORE
/// calling `POST /v1/workflows/start`, so a pending card, a "no", or a closed window leaves
/// nothing on the server.
#[allow(clippy::too_many_arguments)]
async fn repo_confirm_stage(
    state: &Arc<ServerState>,
    peer: &Peer,
    brain: &Arc<BrainService>,
    raw: Value,
    person: bool,
    wait: bool,
    pinned_project: Option<(String, PathBuf)>,
) -> Result<RepoConfirmGateOutcome, RpcError> {
    use tamma_workflows::repo_confirm::RepoConfirmState;
    let Some(workflows) = state.workflows.clone() else {
        return Ok(RepoConfirmGateOutcome::Proceed {
            expected_repo: None,
            local_only: false,
        });
    };
    let Some((project, folder)) = pinned_project else {
        return Ok(RepoConfirmGateOutcome::Proceed {
            expected_repo: None,
            local_only: false,
        });
    };
    // Resolve peer agent status BEFORE opening the card so there is no `.await` gap between
    // card creation and waiter registration.
    let is_agent = super::governance::peer_is_agent(state, peer).await;
    match workflows
        .repo_confirm_stage(&project, &folder)
        .map_err(wf_error)?
    {
        RepoConfirmState::LocalOnly => Ok(RepoConfirmGateOutcome::Proceed {
            expected_repo: None,
            local_only: true,
        }),
        RepoConfirmState::Confirmed(confirmed_slug) => Ok(RepoConfirmGateOutcome::Proceed {
            expected_repo: (!confirmed_slug.is_empty()).then_some(confirmed_slug),
            local_only: false,
        }),
        RepoConfirmState::Mismatch { origin, chosen } => Err(RpcError::new(
            ErrorCode::Conflict,
            tamma_workflows::repo_confirm::mismatch_message(&origin, &chosen),
        )
        .with_data(json!({
            "code": "REPO_CONFIRM.MISMATCH",
            "origin": origin,
            "chosen": chosen,
        }))),
        RepoConfirmState::Declined => Err(RpcError::new(
            ErrorCode::Conflict,
            "Repository confirmation was declined. Nothing was sent to Tamma AI.",
        )
        .with_data(json!({"code": "REPO_CONFIRM.DECLINED"}))),
        RepoConfirmState::Asked {
            task_id,
            host,
            repo,
            ..
        } => {
            if !person || is_agent {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    format!(
                        "Repository `{repo}` is not confirmed for project `{project}`. Confirm it in Tamma Desktop before starting."
                    ),
                )
                .with_data(json!({
                    "code": "REPO_CONFIRM.REQUIRED",
                    "task_id": task_id,
                    "host": host,
                    "repo": repo,
                })));
            }
            if wait {
                let waiter = workflows.register_repo_confirm_waiter(&task_id, None);
                let answer = wait_for_repo_confirm(&workflows, &task_id, &waiter, None).await?;
                return match answer {
                    Some(RepoConfirmState::Confirmed(answered_repo)) => {
                        // Require a positive match between the confirmed repository and the live
                        // `origin` push URL (if `origin` was removed, switched to an unsupported
                        // host, or switched to another repo while pending, do not start).
                        let live = workflows
                            .live_github_push_target(&project, &folder)
                            .map_err(wf_error)?;
                        match live {
                            Some((_, live_slug))
                                if !answered_repo.is_empty()
                                    && live_slug.eq_ignore_ascii_case(&answered_repo) =>
                            {
                                Ok(RepoConfirmGateOutcome::Proceed {
                                    expected_repo: Some(live_slug),
                                    local_only: false,
                                })
                            }
                            Some((_, live_slug)) => Err(RpcError::new(
                                ErrorCode::Conflict,
                                format!(
                                    "The project's push address changed to `{live_slug}` while waiting for confirmation. Confirm `{live_slug}` before starting."
                                ),
                            )
                            .with_data(json!({
                                "code": "REPO_CONFIRM.MISMATCH",
                                "origin": live_slug,
                                "chosen": answered_repo,
                            }))),
                            None => Err(RpcError::new(
                                ErrorCode::Conflict,
                                "The project's git push address changed while waiting for confirmation. Please start the run again.",
                            )
                            .with_data(json!({"code": "REPO_CONFIRM.MISMATCH"}))),
                        }
                    }
                    Some(RepoConfirmState::LocalOnly) => {
                        if standalone_project(state).as_ref()
                            != Some(&(project.clone(), folder.clone()))
                        {
                            return Err(RpcError::new(
                                ErrorCode::Conflict,
                                "The active project changed while waiting for confirmation. Please start the run again.",
                            )
                            .with_data(json!({"code": "REPO_CONFIRM.MISMATCH"})));
                        }
                        // Still require a confirmed test command before calling POST /v1/workflows/start.
                        if let Some(early) = test_command_stage(
                            state,
                            peer,
                            brain,
                            raw.clone(),
                            person,
                            true,
                            Some((project.clone(), folder.clone())),
                            None,
                            true,
                        )
                        .await?
                        {
                            return Ok(RepoConfirmGateOutcome::Early(early));
                        }
                        if standalone_project(state).as_ref()
                            != Some(&(project.clone(), folder.clone()))
                        {
                            return Err(RpcError::new(
                                ErrorCode::Conflict,
                                "The active project changed while waiting for confirmation. Please start the run again.",
                            )
                            .with_data(json!({"code": "REPO_CONFIRM.MISMATCH"})));
                        }
                        // Start the run in local-only mode right here.
                        let p: tamma_brain_client::RunStartParams = params(Some(raw))?;
                        let cached_dc = cached_delivers_changes(brain, p.workflow_id.trim());
                        let started = start_brain_workflow_run_opts(
                            state,
                            brain,
                            p,
                            person,
                            cached_dc,
                            Some((project, folder)),
                            None,
                            true,
                        )
                        .await
                        .map_err(rpc_error)?;
                        Ok(RepoConfirmGateOutcome::Early(started))
                    }
                    Some(RepoConfirmState::Mismatch { origin, chosen }) => Err(RpcError::new(
                        ErrorCode::Conflict,
                        tamma_workflows::repo_confirm::mismatch_message(&origin, &chosen),
                    )
                    .with_data(json!({
                        "code": "REPO_CONFIRM.MISMATCH",
                        "task_id": task_id,
                        "origin": origin,
                        "chosen": chosen,
                    }))),
                    _ => Err(RpcError::new(
                        ErrorCode::Conflict,
                        "Repository confirmation was declined. Nothing was sent to Tamma AI.",
                    )
                    .with_data(json!({"code": "REPO_CONFIRM.DECLINED", "task_id": task_id}))),
                };
            }
            let (brain, deferred_workflows, deferred_state) =
                (brain.clone(), workflows.clone(), state.clone());
            let deferred_project = project.clone();
            let deferred_folder = folder.clone();
            let deferred_task_id = task_id.clone();
            let deadline = std::time::Instant::now() + TEST_COMMAND_DEFERRED_START;
            // Register BEFORE returning so an immediate click sees the live waiter, using the
            // exact same `deadline` checked by `wait_for_repo_confirm`.
            let waiter_guard =
                deferred_workflows.register_repo_confirm_waiter(&deferred_task_id, Some(deadline));
            tokio::spawn(async move {
                let waiter_guard = waiter_guard;
                let answer = wait_for_repo_confirm(
                    &deferred_workflows,
                    &deferred_task_id,
                    &waiter_guard,
                    Some(deadline),
                )
                .await;
                let (local_only, confirmed_slug) = match answer {
                    Ok(Some(RepoConfirmState::Confirmed(answered_repo))) => {
                        match deferred_workflows
                            .live_github_push_target(&deferred_project, &deferred_folder)
                        {
                            Ok(Some((_, live_slug)))
                                if !answered_repo.is_empty()
                                    && live_slug.eq_ignore_ascii_case(&answered_repo) =>
                            {
                                (false, Some(answered_repo))
                            }
                            _ => return,
                        }
                    }
                    Ok(Some(RepoConfirmState::LocalOnly)) => (true, None),
                    _ => return,
                };
                // Also chain the pre-start test command gate BEFORE calling POST /v1/workflows/start.
                if deferred_workflows.has_test_command_store() {
                    use tamma_workflows::test_command::TestCommandState;
                    match deferred_workflows.test_command_stage(&deferred_project, &deferred_folder)
                    {
                        Ok(TestCommandState::Confirmed(_)) => {}
                        Ok(TestCommandState::Asked { .. }) => {
                            let tc = wait_for_answer(
                                &deferred_workflows,
                                &deferred_folder,
                                Some(TEST_COMMAND_DEFERRED_START),
                            )
                            .await;
                            if !matches!(tc, Ok(Some(TestCommandState::Confirmed(_)))) {
                                return;
                            }
                        }
                        _ => return,
                    }
                }
                // Re-validate pinned project identity, live `origin`, and current repository
                // consent immediately before starting in case any of them changed while waiting.
                let pinned = Some((deferred_project.clone(), deferred_folder.clone()));
                if revalidate_pinned_start(
                    &deferred_state,
                    &pinned,
                    confirmed_slug.as_deref(),
                    local_only,
                )
                .is_err()
                {
                    return;
                }
                let Ok(p) = serde_json::from_value::<tamma_brain_client::RunStartParams>(raw)
                else {
                    return;
                };
                let cached_dc = cached_delivers_changes(&brain, p.workflow_id.trim());
                if let Err(e) = start_brain_workflow_run_opts(
                    &deferred_state,
                    &brain,
                    p,
                    person,
                    cached_dc,
                    Some((deferred_project, deferred_folder)),
                    confirmed_slug,
                    local_only,
                )
                .await
                {
                    tracing::warn!(
                        code = %e.stable_code(),
                        "a Tamma AI run waiting on repository confirmation could not start"
                    );
                }
            });
            Ok(RepoConfirmGateOutcome::Early(json!({
                "status": "awaiting_repo_confirm",
                "run_id": Value::Null,
                "repo_confirm": {"task_id": task_id, "host": host, "repo": repo},
                "message": format!("Is {repo} this project's repository? Confirm within 24 hours to continue this run (it starts once all required repository and test-command confirmations are complete)."),
            })))
        }
    }
}

async fn wait_for_repo_confirm(
    workflows: &tamma_workflows::Workflows,
    task_id: &str,
    guard: &tamma_workflows::repo_confirm::RepoConfirmWaiterGuard,
    deadline: Option<std::time::Instant>,
) -> Result<Option<tamma_workflows::repo_confirm::RepoConfirmState>, RpcError> {
    use tamma_workflows::repo_confirm::RepoConfirmState;
    loop {
        if let Some(dl) = deadline {
            if guard.expire_if_unclaimed(dl) {
                return Ok(None);
            }
        }
        if let Some(answer) = workflows.repo_confirm_answer(task_id).map_err(wf_error)? {
            // Only consume an affirmative answer if the answer transaction explicitly claimed
            // this waiter (i.e. returned `resumed: true`). If the answer returned `resumed: false`
            // (expired or answered before registration), do not start a duplicate run.
            if matches!(
                answer,
                RepoConfirmState::Confirmed(_) | RepoConfirmState::LocalOnly
            ) && !guard.is_claimed()
            {
                return Ok(None);
            }
            return Ok(Some(answer));
        }
        tokio::time::sleep(TEST_COMMAND_POLL).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn test_command_stage(
    state: &Arc<ServerState>,
    peer: &Peer,
    brain: &Arc<BrainService>,
    raw: Value,
    person: bool,
    wait: bool,
    pinned_project: Option<(String, PathBuf)>,
    expected_repo: Option<String>,
    local_only: bool,
) -> Result<Option<Value>, RpcError> {
    use tamma_workflows::test_command::TestCommandState;
    let Some(workflows) = state.workflows.clone() else {
        return Ok(None);
    };
    if !workflows.has_test_command_store() {
        return Ok(None);
    }
    let Some((project, folder)) = pinned_project else {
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
    let deferred_project = project.clone();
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
        // Re-validate pinned project identity and live `origin` immediately before starting
        // (including when the project initially had no remote and acquired one while waiting).
        if standalone_project(&deferred_state).as_ref()
            != Some(&(deferred_project.clone(), deferred_folder.clone()))
        {
            return;
        }
        if !local_only {
            use tamma_workflows::ports::PushTargetCheck;
            match deferred_workflows.check_push_target(&deferred_project, &deferred_folder) {
                Ok(PushTargetCheck::Confirmed(live_slug))
                    if expected_repo
                        .as_deref()
                        .is_some_and(|exp| live_slug.eq_ignore_ascii_case(exp)) => {}
                Ok(PushTargetCheck::NoTarget) if expected_repo.is_none() => {}
                _ => return,
            }
        }
        let Ok(p) = serde_json::from_value::<tamma_brain_client::RunStartParams>(raw) else {
            return;
        };
        let cached_dc = cached_delivers_changes(&brain, p.workflow_id.trim());
        if let Err(e) = start_brain_workflow_run_opts(
            &deferred_state,
            &brain,
            p,
            person,
            cached_dc,
            Some((deferred_project, deferred_folder)),
            expected_repo,
            local_only,
        )
        .await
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

fn cached_catalog_roles(brain: &BrainService, workflow_id: &str) -> Option<Vec<String>> {
    let roles: Vec<String> = brain
        .cached_workflow_catalog()
        .ok()
        .flatten()
        .and_then(|c| c.workflows.into_iter().find(|e| e.id == workflow_id))
        .map(|e| {
            let mut out: Vec<String> = e
                .roles
                .into_iter()
                .map(|r| r.canonical().as_str().to_owned())
                .collect();
            out.sort();
            out.dedup();
            out
        })
        .unwrap_or_default();
    (!roles.is_empty()).then_some(roles)
}

/// Reserved prefix for daemon-generated retry `client_request_id`s after a pre-drive gate
/// cancels an earlier remote attempt. Caller-supplied ids may not use this prefix so a retry
/// can never collide with an unrelated request on an idempotent Brain server.
const RESERVED_GATE_RETRY_PREFIX: &str = "tamma-gate-";

/// Starts a `brain.run.start` request as a real `tamma-ai.<playbook>` workflow row so every
/// playbook run gets managed worktree isolation, local step outputs, and standard completion
/// checks (no standalone workflow-less runs).
#[allow(clippy::too_many_arguments)]
async fn start_brain_workflow_run_opts(
    state: &Arc<ServerState>,
    brain: &Arc<BrainService>,
    mut p: tamma_brain_client::RunStartParams,
    person: bool,
    cached_dc: Option<bool>,
    pinned_project: Option<(String, PathBuf)>,
    expected_repo: Option<String>,
    local_only: bool,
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
    if p.client_request_id
        .as_deref()
        .is_some_and(|cid| cid.starts_with(RESERVED_GATE_RETRY_PREFIX))
    {
        return Err(BrainClientError::Invalid(
            "client_request_id cannot use the reserved `tamma-gate-` prefix".into(),
        ));
    }
    // Scrub and validate the issue request BEFORE creating any persistent workflow row so raw
    // secrets or invalid oversized inputs never hit `workflows.sqlite`.
    let scrubbed_title = tamma_brain_client::scrub::scrub_request_text(p.issue.title.trim());
    let scrubbed_summary = tamma_brain_client::scrub::scrub_request_text(
        p.issue.summary.as_deref().unwrap_or_default(),
    );
    let scrubbed_labels: Vec<String> = p
        .issue
        .labels
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|l| tamma_brain_client::scrub::scrub_request_text(l))
        .collect();
    if scrubbed_title.is_empty()
        || scrubbed_title.chars().count() > tamma_brain_client::protocol::limits::MAX_TITLE_CHARS
    {
        return Err(BrainClientError::Invalid(format!(
            "issue title must be 1-{} characters",
            tamma_brain_client::protocol::limits::MAX_TITLE_CHARS
        )));
    }
    if scrubbed_summary.chars().count() > tamma_brain_client::protocol::limits::MAX_SUMMARY_CHARS {
        return Err(BrainClientError::Invalid(format!(
            "issue summary must be at most {} characters",
            tamma_brain_client::protocol::limits::MAX_SUMMARY_CHARS
        )));
    }
    if playbook != tamma_brain_client::triage::DESKTOP_TRIAGE_WORKFLOW_ID {
        tamma_brain_client::devruns::check_unsupported_start_labels(&scrubbed_labels)?;
    }
    let preview_req = tamma_brain_client::protocol::StartRunRequest {
        workflow_id: playbook.clone(),
        issue: tamma_brain_client::protocol::IssueContext {
            title: tamma_brain_client::protocol::WIRE_REQUEST_TITLE.to_owned(),
            summary: String::new(),
            labels: tamma_brain_client::devruns::allowed_labels(&scrubbed_labels),
            language: None,
        },
        client_request_id: p.client_request_id.clone(),
        protocol_version: None,
        run_context: None,
        capabilities: None,
        follow_up_of: None,
        client_facts: None,
        inputs: p.inputs.clone(),
    };
    tamma_brain_client::client::validate_start(&preview_req)?;
    let (project_id, repo_path) = match pinned_project {
        Some((proj, folder)) => (proj, Some(folder)),
        None => (tamma_workflows::orc::DEFAULT_PROJECT.to_owned(), None),
    };
    let brief = if !scrubbed_summary.trim().is_empty() {
        format!("{}\n\n{}", scrubbed_title.trim(), scrubbed_summary.trim())
    } else {
        scrubbed_title.trim().to_owned()
    };
    let seat_scope = brain
        .signed_in_identity()
        .or_else(|| brain.github_seat_key());
    let mut wf = workflows
        .create_cloud_workflow_for_brain_run(tamma_workflows::engine::BrainWorkflowStart {
            playbook: &playbook,
            project_id: &project_id,
            repo_path: repo_path.as_deref(),
            brief: &brief,
            issue_title: scrubbed_title.trim(),
            issue_summary: &scrubbed_summary,
            issue_labels: &scrubbed_labels,
            person,
            client_request_id: p.client_request_id.as_deref(),
            seat_scope: seat_scope.as_deref(),
        })
        .map_err(|e| BrainClientError::Local(e.message))?;
    if local_only {
        workflows
            .set_workflow_local_only(&wf.workflow_id)
            .map_err(|e| BrainClientError::Local(e.message))?;
        if let Some(obj) = wf.params.as_object_mut() {
            obj.insert("local_only".into(), json!(true));
        }
    }
    if let Some(retry_cid) = wf
        .outputs
        .get("cloud_binding")
        .and_then(|b| b["retry_request_id"].as_str())
        .filter(|s| !s.is_empty())
    {
        p.client_request_id = Some(retry_cid.to_owned());
    }
    let exec = Arc::new(crate::brain_exec::DaemonExecutor::new(
        state.providers.clone(),
        repo_path,
        Arc::downgrade(&workflows),
        Some(wf.clone()),
        state.agent_pids.clone(),
    ));
    let wf_id = wf.workflow_id.clone();
    let wf_for_start = workflows.clone();
    let wf_clone_start = wf.clone();
    let wf_id_start = wf_id.clone();
    let playbook_start = playbook.clone();
    let expected_repo_start = expected_repo;
    let on_started: tamma_brain_client::service::RunStartedObserver =
        Arc::new(move |run_id: &str, started_dc: Option<bool>| {
            let effective_dc = started_dc.or(cached_dc).unwrap_or(true);
            if effective_dc {
                let repo_ready = wf_for_start
                    .cloud_repo_confirm_ready(&wf_clone_start, expected_repo_start.as_deref())
                    .map_err(|e| BrainClientError::Local(e.message))?;
                if !repo_ready {
                    return Err(BrainClientError::Local("REPO_CONFIRM.REQUIRED".into()));
                }
                let ready = wf_for_start
                    .cloud_test_command_ready(&wf_clone_start)
                    .map_err(|e| BrainClientError::Local(e.message))?;
                if !ready {
                    return Err(BrainClientError::Local("TEST_COMMAND.REQUIRED".into()));
                }
            }
            wf_for_start
                .bind_cloud_workflow_run(&wf_id_start, &playbook_start, run_id, effective_dc)
                .map_err(|e| BrainClientError::Local(e.message))
        });
    let wf_for_finish = workflows.clone();
    let wf_id_finish = wf_id.clone();
    let playbook_finish = playbook.clone();
    let on_finish = Arc::new(move |run_id: &str, status: &str| {
        if let Err(e) =
            wf_for_finish.finish_cloud_workflow_run(&wf_id_finish, &playbook_finish, run_id, status)
        {
            tracing::warn!(error = %e, "could not finalize brain workflow run");
            let _ =
                wf_for_finish.record_cloud_verification_error(&wf_id_finish, run_id, &e.message);
        }
    });
    let mut out = match brain
        .run_in_workflow(p, exec, Some(on_started), Some(on_finish))
        .await
    {
        Ok(v) => v,
        Err(e) => {
            if matches!(
                &e,
                BrainClientError::Local(msg)
                    if msg == "TEST_COMMAND.REQUIRED" || msg == "REPO_CONFIRM.REQUIRED"
            ) {
                let _ = workflows.bump_cloud_gate_attempt(&wf_id);
            }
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

    /// #1116 review: only a sign-in that happened tells the flow store a connection is back,
    /// through the real `dispatch`: a session set, or a browser sign-in whose status says it
    /// completed. A sign-in still pending, polled every second or two, does not; nor does a
    /// call that failed, nor any other method.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_a_sign_in_that_happened_tells_the_flow_store() {
        use tamma_brain_client::mock::{MockBrain, SeatLedger};
        use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};

        let ledger = SeatLedger::default();
        let mock = MockBrain::start_with_ledger(ledger.clone(), "MARKER")
            .await
            .unwrap();
        let auth = MockAuthServer::start(
            ledger,
            MockAuthOptions {
                brain_url: Some(mock.url()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let mut cfg = crate::DaemonConfig::new(root.clone());
        cfg.brain.url_override = None;
        cfg.brain.auth_url_override = Some(auth.url());
        cfg.brain.login_poll_unit = Duration::from_millis(10);
        let mut state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            Duration::from_secs(1),
        );
        state.brain = Some(Arc::new(
            BrainService::open(
                cfg.brain,
                Arc::new(tamma_brain_client::service::RefusingExecutor),
            )
            .unwrap(),
        ));
        let state = Arc::new(state);
        let peer = Peer {
            principal: tamma_core::PrincipalId::local_user("fixture"),
            pid: Some(std::process::id()),
            consent_surface: false,
            user_session: super::super::UserSessionKind::DesktopCapability,
        };
        let call = |method: &'static str, params: Value| {
            let (state, peer) = (state.clone(), peer.clone());
            async move { dispatch(&state, &peer, method, Some(params)).await }
        };
        // Whether the flow store was told since last asked (a permit waits for it).
        let told = || async {
            let connected = state.flow_store_connected.notified();
            tokio::time::timeout(Duration::from_millis(100), connected)
                .await
                .is_ok()
        };

        call("brain.configure", json!({"tamma_ai_enabled": true}))
            .await
            .unwrap();
        let login = call("brain.login.start", json!({"label": "CI laptop"}))
            .await
            .unwrap();
        assert_eq!(login["status"], "pending");
        let login_id = login["login_id"].clone();
        for _ in 0..3 {
            let v = call("brain.login.status", json!({"login_id": login_id}))
                .await
                .unwrap();
            assert_eq!(v["status"], "pending");
        }
        call("brain.status", json!({})).await.unwrap();
        assert!(!told().await, "a pending sign-in is not one");

        assert!(auth.approve_latest());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let v = call("brain.login.status", json!({"login_id": login_id}))
                .await
                .unwrap();
            if v["status"] == "completed" {
                break;
            }
            assert_eq!(v["status"], "pending", "{v}");
            assert!(!told().await, "a pending sign-in is not one");
            assert!(
                std::time::Instant::now() < deadline,
                "sign-in never finished"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(told().await, "a completed sign-in is one");

        assert!(call("brain.auth.set_session", json!({})).await.is_err());
        assert!(!told().await, "a call that failed is not one");
        let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"team"}"#);
        let seat = ["h.", claims.as_str(), ".s"].concat();
        call("brain.auth.set_session", json!({"seat_jwt": seat}))
            .await
            .unwrap();
        assert!(told().await, "a session set is one");
        for (method, answer) in [
            ("brain.status", json!({"status": "completed"})),
            ("brain.login.start", json!({"status": "completed"})),
            ("brain.login.status", json!({"status": "denied"})),
        ] {
            assert!(!signed_in(method, &answer), "{method}");
        }
        assert!(signed_in("brain.auth.enroll_test_seat", &json!({})));
    }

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

    #[test]
    fn rpc_error_maps_client_update_required_422_and_426_to_plain_copy() {
        let cell_422 = rpc_error(BrainClientError::Api {
            status: 422,
            code: Some(tamma_brain_client::protocol::ErrorCode::ClientUpdateRequired),
            message: "internal capability list must not leak".into(),
            retry_after_ms: None,
        });
        assert_eq!(cell_422.kind(), Some(ErrorCode::Conflict));
        assert_eq!(
            cell_422.message,
            tamma_brain_client::error::CLIENT_UPDATE_REQUIRED_MESSAGE
        );
        assert!(!cell_422.message.contains("internal capability"));
        let d422 = cell_422.data.expect("structured error data");
        assert_eq!(d422["code"], "BRAIN.CLIENT_UPDATE_REQUIRED");
        assert_eq!(d422["status"], 422);

        let gw_426 = rpc_error(BrainClientError::Api {
            status: 426,
            code: Some(tamma_brain_client::protocol::ErrorCode::ProtocolUpdateRequired),
            message: "raw upgrade details must not leak".into(),
            retry_after_ms: None,
        });
        assert_eq!(gw_426.kind(), Some(ErrorCode::Conflict));
        assert_eq!(
            gw_426.message,
            tamma_brain_client::error::CLIENT_UPDATE_REQUIRED_MESSAGE
        );
        let d426 = gw_426.data.expect("structured error data");
        assert_eq!(d426["code"], "PROTOCOL.UPDATE_REQUIRED");
        assert_eq!(d426["status"], 426);
    }
}
