use super::*;
use crate::{
    driver::{build_receipt, StepContext},
    protocol::{ExactCall, ReceiptStatus},
};

#[test]
fn interrupted_configuration_uses_volatile_issuer_storage_and_refuses_steps() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let svc = BrainService::open(
        BrainConfig::new(dir.path().into()),
        Arc::new(RefusingExecutor),
    )?;
    svc.set_issuer_vault(Arc::new(crate::oidc::MemoryVault::default()));
    svc.issuer_vault().set("fixture", "value")?;
    assert!(svc.issuer_vault().get("fixture")?.is_some());
    crate::interrupt_lock_owner(|| {
        svc.issuer_vault
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    assert!(svc.issuer_vault().get("fixture")?.is_none());
    crate::interrupt_lock_owner(|| {
        svc.exec
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    let directive = serde_json::from_value(json!({
        "step_id": "check", "step_seq": 1, "stage_id": "verify", "pack_version": "1",
        "workflow_version": "1", "role": "implementer", "recommended_tier": "fast",
        "compiled_brief": "", "acceptance_checks": [], "max_retries": 0,
        "directive_hash": "fixture", "expires_at_ms": 0, "watermark_id": "fixture"
    }))
    .map_err(|e| BrainClientError::Invalid(e.to_string()))?;
    let context = StepContext {
        run_id: "r",
        depth: 0,
        directive: &directive,
        cancel: &svc.shutdown,
    };
    let call = ExactCall::VerifyGate {
        gate_id: "test".into(),
        required_checks: vec![],
        checks: Vec::new(),
    };
    let outcome = svc.executor().execute(&context, &call);
    assert!(outcome.note.as_deref() == Some("verify_gate.no_executor"));
    assert_eq!(build_receipt(vec![outcome]).status, ReceiptStatus::Blocked);
    Ok(())
}

#[test]
fn invalid_response_keys_return_a_local_error() {
    let bad = std::collections::BTreeMap::from([((1, 2), true)]);
    assert!(
        matches!(to_json(&bad),Err(BrainClientError::Local(m)) if m.contains("key must be a string"))
    );
}

#[test]
fn changing_the_signin_identity_cancels_each_registered_run() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let svc = BrainService::open(
        BrainConfig::new(dir.path().into()),
        Arc::new(RefusingExecutor),
    )?;
    let tokens = [CancellationToken::new(), CancellationToken::new()];
    for (i, t) in tokens.iter().enumerate() {
        svc.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(format!("run-{i}"), t.clone());
    }
    let view = LoginView {
        login_id: "fixture-login".into(),
        status: LoginStatus::Pending,
        user_code: None,
        verification_uri: None,
        verification_uri_complete: None,
        expires_at_ms: None,
        detail: None,
        reason: None,
        email: None,
        seat_tier: None,
        tamma_ai_enabled: None,
        device_registered: None,
    };
    let flow = svc.login_flow(LoginParts {
        auth: DeviceAuthClient::new(svc.http.clone(), "http://127.0.0.1:1".into()),
        brain_origin: "http://127.0.0.1:1".into(),
        brain_source: "config",
        label: None,
        view: &view,
        initial_retried: false,
        issuer: None,
    });
    assert!(format!("{flow:?}").contains("fixture-login"));
    assert!(format!("{:?}", svc.seat_auth()?).contains("brain_origin"));
    (flow.cancel_runs)();
    assert!(tokens.iter().all(CancellationToken::is_cancelled));
    Ok(())
}

#[test]
fn run_pending_attaches_root_run_id_for_child_waits_and_omits_it_for_root_waits() -> BrainResult<()>
{
    let dir = tempfile::tempdir()?;
    let svc = BrainService::open(
        BrainConfig::new(dir.path().into()),
        Arc::new(RefusingExecutor),
    )?;
    svc.store.insert_run(&crate::store::NewRun {
        run_id: "root-run",
        parent_run_id: None,
        depth: 0,
        workflow_id: "desktop-issue-cycle",
        pack_version: "1",
        workflow_version: "1",
        stage_id: "coding",
        step_seq: 2,
        run_token: "tok-root",
        delivers_changes: None,
    })?;
    svc.store.insert_run(&crate::store::NewRun {
        run_id: "child-run",
        parent_run_id: Some("root-run"),
        depth: 1,
        workflow_id: "desktop-coding",
        pack_version: "1",
        workflow_version: "1",
        stage_id: "green",
        step_seq: 4,
        run_token: "tok-child",
        delivers_changes: None,
    })?;
    let wait = |run_id: &str, wait_id: &str| crate::driver::PendingHuman {
        run_id: run_id.into(),
        root_run_id: None,
        wait_id: wait_id.into(),
        step_seq: 1,
        stage_id: "green".into(),
        kind: crate::protocol::HumanWaitKind::Escalation,
        reason_code: Some("needs_debug".into()),
        question: "Continue?".into(),
        options: vec![],
        action_key: None,
        expires_at_ms: 0,
        requires_user_answer: false,
        binds: None,
        plan_stage_id: None,
        plan_body: None,
        plan_sha256: None,
        plan_truncated: false,
        plan_invalid: false,
        has_structured_bind: false,
        approval_unchecked: false,
    };
    let _rx_root = svc.waits.register(wait("root-run", "w-root"));
    let _rx_child = svc.waits.register(wait("child-run", "w-child"));

    let all = svc.run_pending(RunPendingParams { run_id: None })?;
    let pending = all["pending"].as_array().expect("pending array");
    let root_entry = pending.iter().find(|w| w["run_id"] == "root-run").unwrap();
    let child_entry = pending.iter().find(|w| w["run_id"] == "child-run").unwrap();
    assert!(root_entry.get("root_run_id").is_none(), "{root_entry}");
    assert_eq!(child_entry["root_run_id"], "root-run", "{child_entry}");
    Ok(())
}

/// A resume try that failed on this computer (its store, its input, its Brain URL) is not the
/// cell's answer: it is tried again and counted (`FailedHere`), never refused for good and
/// never left uncounted. A refusal of the cell's own asks the person; what only this
/// computer can put right waits uncounted.
#[test]
fn a_resume_try_that_failed_here_is_tried_again_and_counted() {
    for here in [
        BrainClientError::Local(String::new()),
        BrainClientError::Invalid(String::new()),
        BrainClientError::InvalidUrl(String::new()),
    ] {
        assert!(
            matches!(failed_try(&here), Pick::FailedHere),
            "{}",
            here.stable_code()
        );
    }
    let refused = BrainClientError::Api {
        status: 403,
        code: Some(crate::protocol::ErrorCode::Forbidden),
        message: String::new(),
        retry_after_ms: None,
    };
    assert!(matches!(
        failed_try(&refused),
        Pick::Escalate(RESUME_REFUSED)
    ));
    assert!(matches!(
        failed_try(&BrainClientError::NotSignedIn),
        Pick::Later
    ));
    assert!(matches!(
        failed_try(&BrainClientError::Transport(String::new())),
        Pick::CellLater
    ));
}
