//! Epic D10 JSON-RPC methods: native Tamma Lawh (`lawh.*`, aliased as `reading_room.*`).
//!
//! The daemon is a thin host around the standalone [`tamma_lawh::Lawh`] library, which owns
//! `TAMMA_HOME/lawh` (tenant catalog, wrapped keys and per-tenant encrypted blobs). Catalog
//! rows and their events commit in one transaction (a transactional outbox) and are drained
//! into the event store with the outbox key as the store `command_id`, so redelivery after a
//! crash is idempotent.
//!
//! Decisions bound to workflow gates are resumed through [`WorkflowGateResumer`], which calls
//! `task.respond` (driving the resumed workflow) with a deterministic command id (`lawh-gate-<resumeId>`): a crash between
//! the workflow resume and the Lawh consume replays the receipt instead of resuming twice.
//!
//! Lawh is for people signed in with a Tamma account: while signed out every `lawh.*` call is
//! refused with `LAWH.SIGNED_OUT` (Desktop then answers decisions inline in the chat through
//! `task.respond`), except `lawh.hosted_status`, which says so. Signed in, Lawh is still off
//! until the account turns hosted Lawh on (`lawh.hosted_consent`, default off): until then
//! every `lawh.*` call except the status, the opt-in, export and erasure is refused with
//! `LAWH.NOT_ENABLED`, exactly like signed out for Desktop. Turned on, the personal workspace
//! mirrors to hosted Lawh ([`super::lawh_hosted`]).

use std::sync::{Arc, Weak};

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_lawh::{ErrorKind, GateResume, GateResumer, Lawh, LawhError, LawhEvent};

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;

/// Store principal for Lawh-runtime appends.
pub(crate) const STORE_PRINCIPAL: &str = tamma_workflows::tasks::LAWH_PRINCIPAL;

pub(crate) fn handles(method: &str) -> bool {
    super::lawh_hosted::HOSTED_METHODS.contains(&method) || Lawh::handles(method)
}

fn signed_out() -> RpcError {
    RpcError::new(
        ErrorCode::InvalidRequest,
        "Lawh needs a Tamma account. Sign in to Tamma to use Lawh.",
    )
    .with_data(json!({"code": "LAWH.SIGNED_OUT", "status": 401}))
}

fn not_enabled() -> RpcError {
    RpcError::new(
        ErrorCode::InvalidRequest,
        "Lawh is off for this Tamma account. Turn on hosted Lawh in Settings to use it.",
    )
    .with_data(json!({"code": "LAWH.NOT_ENABLED", "status": 403}))
}

/// Whether the signed-in account turned hosted Lawh on (off without a stable account subject).
async fn opted_in(state: &Arc<ServerState>) -> bool {
    let (Some(brain), Some(lawh)) = (state.brain.clone(), state.lawh.clone()) else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        brain
            .signed_in_identity()
            .map(|s| super::lawh_hosted::account_key_for(&s))
            .is_some_and(|k| lawh.hosted_consent(&k).unwrap_or(false))
    })
    .await
    .unwrap_or(false)
}

/// Whether a Tamma account is signed in (a file read, off the async runtime).
async fn signed_in(state: &Arc<ServerState>) -> bool {
    let Some(brain) = state.brain.clone() else {
        return false;
    };
    tokio::task::spawn_blocking(move || brain.is_signed_in())
        .await
        .unwrap_or(false)
}

async fn hosted_dispatch(
    state: &Arc<ServerState>,
    principal: &str,
    method: &str,
    raw: Value,
    signed_in: bool,
) -> Result<Value, RpcError> {
    let hosted = state.lawh_hosted.clone();
    let fail = |code: String| {
        RpcError::new(ErrorCode::InvalidRequest, "hosted Lawh is unavailable")
            .with_data(json!({"code": code}))
    };
    match (method, hosted) {
        ("lawh.hosted_status", None) => Ok(json!({
            "configured": false, "signedIn": signed_in, "optedIn": signed_in && opted_in(state).await,
            "linked": false, "pending": 0, "blocked": 0, "failed": 0,
        })),
        ("lawh.hosted_consent", Some(h)) => h.set_consent(principal, &raw).await.map_err(fail),
        ("lawh.hosted_export", Some(h)) => h
            .export(principal, &raw, &state.state_root.path().join("lawh"))
            .await
            .map_err(fail),
        ("lawh.hosted_delete_workspace", Some(h)) => {
            h.erase(principal, "workspace").await.map_err(fail)
        }
        ("lawh.hosted_delete_account", Some(h)) => {
            h.erase(principal, "account").await.map_err(fail)
        }
        ("lawh.hosted_status", Some(h)) => Ok(h.status(principal).await),
        ("lawh.hosted_view", None) => {
            // Not configured: the page lives only in this computer's Lawh.
            let svc = state
                .lawh
                .clone()
                .ok_or_else(|| fail("LAWH.UNAVAILABLE".into()))?;
            let who = principal.to_owned();
            tokio::task::spawn_blocking(move || {
                svc.hosted_page(
                    &who,
                    raw["workspace"].as_str(),
                    raw["project"].as_str(),
                    raw["page"].as_str().unwrap_or_default(),
                )
            })
            .await
            .map_err(|_| fail("LAWH.HOSTED.TASK".into()))?
            .map_err(rpc_error)
        }
        ("lawh.hosted_view", Some(h)) => h.view(principal, &raw).await.map_err(fail),
        ("lawh.hosted_open", Some(h)) => h.open(principal, &raw).await.map_err(fail),
        ("lawh.hosted_sync", Some(h)) => {
            let _ = h.run_once().await;
            Ok(h.status(principal).await)
        }
        _ => Err(fail("LAWH.HOSTED.NOT_CONFIGURED".into())),
    }
}

fn error_code(kind: ErrorKind) -> ErrorCode {
    match kind {
        ErrorKind::Invalid | ErrorKind::Unprocessable => ErrorCode::InvalidParams,
        ErrorKind::NotFound => ErrorCode::NotFound,
        ErrorKind::Conflict => ErrorCode::Conflict,
        ErrorKind::Unauthenticated | ErrorKind::Forbidden => ErrorCode::InvalidRequest,
        ErrorKind::Internal => ErrorCode::Internal,
    }
}

fn rpc_error(e: LawhError) -> RpcError {
    let mut data = json!({"code": e.code, "status": e.kind.status()});
    if let Some(extra) = e.data {
        data["details"] = extra;
    }
    RpcError::new(error_code(e.kind), e.message).with_data(data)
}

/// Converts an outbox event into an idempotent store append.
pub(crate) fn store_request(e: &LawhEvent) -> Result<tamma_store::AppendRequest, String> {
    use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest};
    let ty = EventType::parse(&e.event_type).map_err(|err| err.to_string())?;
    let mut event = NewEvent::new(ty, e.payload.clone());
    for (k, v) in &e.tags {
        event = event.with_tag(k, v).map_err(|err| err.to_string())?;
    }
    let digest = RequestDigest::compute(
        "lawh.event",
        &json!({"type": e.event_type, "payload": e.payload, "tags": e.tags}),
    );
    let mut req = tamma_store::AppendRequest::events(vec![event]);
    req.command = Some(tamma_store::CommandIdentity {
        principal: PrincipalId::new(STORE_PRINCIPAL)
            .expect("STORE_PRINCIPAL is a valid principal ID"),
        command_id: CommandId::parse(&e.key).map_err(|err| err.to_string())?,
        digest,
    });
    Ok(req)
}

/// The daemon sink: appends each outbox event to the DCB store. Transient failures retry on
/// the next flush; an event the store rejects as invalid is logged (type only) and skipped.
pub(crate) fn store_sink(store: tamma_store::Store) -> tamma_lawh::EventSink {
    Arc::new(move |e: &LawhEvent| {
        let req = match store_request(e) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, event_type = %e.event_type, "dropping an invalid lawh event");
                return Ok(());
            }
        };
        match store.append(req) {
            Ok(_) => Ok(()),
            Err(err)
                if matches!(
                    err.code(),
                    ErrorCode::InvalidParams
                        | ErrorCode::CommandIdReuse
                        | ErrorCode::UnsupportedSchema
                ) =>
            {
                tracing::warn!(error = %err, event_type = %e.event_type, "store rejected a lawh event");
                Ok(())
            }
            Err(err) => Err(err.to_string()),
        }
    })
}

/// The `task.respond` call for a gate answered in Lawh.
fn respond_params(r: &GateResume) -> Value {
    let mut params = json!({
        "task_id": r.task_id,
        "expected_revision": r.task_revision,
        "command_id": r.command_id(),
        "response": r.response,
    });
    // Lawh answers carry no text, so the note is Tamma's wording. The daemon marks it as
    // Tamma's because it is sent as `STORE_PRINCIPAL`, never from a field in these params.
    match r.response.as_str() {
        "request_revision" => params["feedback"] = json!("Revision requested in Lawh"),
        "reject" => params["reason"] = json!("Rejected in Lawh"),
        _ => {}
    }
    params
}

/// Resumes bound workflow gates through the D4 task inbox.
#[derive(Debug)]
pub(crate) struct WorkflowGateResumer(pub Weak<tamma_workflows::Workflows>);

impl GateResumer for WorkflowGateResumer {
    fn resume(&self, r: &GateResume) -> Result<Value, String> {
        let wf = self
            .0
            .upgrade()
            .ok_or_else(|| "LAWH.GATE.RUNTIME_UNAVAILABLE".to_owned())?;
        match wf.task_respond(respond_params(r), STORE_PRINCIPAL) {
            Ok(v) => Ok(json!({
                "outcome": "resumed",
                "taskId": r.task_id,
                "workflowStatus": v["workflow"]["status"].as_str().unwrap_or("pending"),
            })),
            // Terminal answers: the task moved on (decided elsewhere, superseded or gone), so
            // the binding is consumed with the reason rather than retried forever.
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::Conflict | ErrorCode::NotFound | ErrorCode::InvalidParams
                ) =>
            {
                let code = e
                    .data
                    .as_ref()
                    .and_then(|d| d.get("code"))
                    .and_then(Value::as_str)
                    .unwrap_or("TASK.RESPOND.REJECTED")
                    .to_owned();
                Ok(json!({"outcome": "superseded", "taskId": r.task_id, "code": code}))
            }
            Err(_) => Err("LAWH.GATE.RESUME_DEFERRED".to_owned()),
        }
    }
}

/// Drains pending gate resumes (no-op without a workflow runtime).
pub(crate) fn drain_gates(lawh: &Lawh, workflows: Option<&Arc<tamma_workflows::Workflows>>) {
    let Some(wf) = workflows else { return };
    let resumer = WorkflowGateResumer(Arc::downgrade(wf));
    match lawh.drain_gates(&resumer) {
        Ok(0) => {}
        Ok(n) => tracing::info!(consumed = n, "lawh gate resumes delivered"),
        Err(e) => tracing::warn!(code = e.code, "lawh gate drain failed"),
    }
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let principal = peer.principal.as_str().to_owned();
    let signed_in = signed_in(state).await;
    if state.lawh_sign_in_required && !signed_in && method != "lawh.hosted_status" {
        return Err(signed_out());
    }
    if state.lawh_sign_in_required
        && !super::lawh_hosted::CONSENT_EXEMPT.contains(&method)
        && !opted_in(state).await
    {
        return Err(not_enabled());
    }
    if let Some(h) = &state.lawh_hosted {
        h.note_principal(&principal);
    }
    if super::lawh_hosted::HOSTED_METHODS.contains(&method) {
        return hosted_dispatch(
            state,
            &principal,
            method,
            raw.unwrap_or(Value::Null),
            signed_in,
        )
        .await;
    }
    let svc = state.lawh.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "lawh is unavailable: lawh state failed to open at daemon start",
        )
    })?;
    let workflows = state.workflows.clone();
    let method = method.to_owned();
    let raw = raw.unwrap_or(Value::Null);
    let hosted = state.lawh_hosted.clone();
    let task = move || {
        let out = svc.call(&method, &principal, raw);
        if out.is_ok() {
            drain_gates(&svc, workflows.as_ref());
        }
        out
    };
    let out = tokio::task::spawn_blocking(task).await;
    // A local change may have queued work for hosted Lawh: drain it now (no-op otherwise).
    if let Some(h) = hosted {
        h.kick();
    }
    match out {
        Ok(r) => r.map_err(rpc_error),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "lawh task failed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_store_does_not_acknowledge_a_lawh_answer() {
        let dir = tempfile::tempdir().expect("create Lawh fixture");
        let root = tamma_core::StateRoot::open(dir.path()).expect("open state root");
        let store = tamma_store::Store::open(&root, Default::default()).expect("open event store");
        let sink = store_sink(store.clone());
        store.shutdown();

        let answer = LawhEvent {
            key: tamma_core::CommandId::generate().to_string(),
            event_type: "READING_ROOM.ANSWER.RECORDED".into(),
            payload: json!({"decisionId": "review", "optionId": "accept"}),
            tags: vec![],
            tenant_id: "example".into(),
            project_id: None,
            project_seq: None,
        };
        assert!(sink(&answer).is_err());
    }

    fn gate_answer(response: &str) -> GateResume {
        GateResume {
            tenant_id: "example".into(),
            resume_id: "r1".into(),
            binding_id: "b1".into(),
            project_id: "p1".into(),
            page_id: "page".into(),
            decision_id: "d1".into(),
            revision: 1,
            document_digest: "digest".into(),
            workflow_id: "wf".into(),
            workflow_generation: 1,
            bookmark_id: "bm".into(),
            task_id: "task".into(),
            task_revision: 2,
            option_id: response.into(),
            response: response.into(),
            receipt: json!({}),
        }
    }

    #[test]
    fn a_lawh_answer_sends_tammas_note_without_a_wire_marker() {
        let revise = respond_params(&gate_answer("request_revision"));
        assert_eq!(revise["feedback"], "Revision requested in Lawh");
        assert_eq!(revise.get("system_note"), None);

        let reject = respond_params(&gate_answer("reject"));
        assert_eq!(reject["reason"], "Rejected in Lawh");
        assert_eq!(reject.get("system_note"), None);

        let accept = respond_params(&gate_answer("accept"));
        assert_eq!(
            accept,
            json!({"task_id": "task", "expected_revision": 2, "command_id": "lawh-gate-r1", "response": "accept"})
        );
    }
}
