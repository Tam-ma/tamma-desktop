use super::*;
use futures_util::FutureExt;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tamma_core::{ErrorCode, PrincipalId, StateRoot};
use tamma_store::Store;
use tokio::runtime::Builder;
use tokio_util::sync::CancellationToken;

type Reply<'a> = Pin<Box<dyn Future<Output = Result<Value, rpc::RpcError>> + 'a>>;

#[test]
fn requests_report_the_service_that_could_not_start_after_runtime_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let mut state = router::ServerState::new(
        store.clone(),
        root.clone(),
        CancellationToken::new(),
        Duration::from_secs(1),
    );
    let mut cfg = crate::DaemonConfig::new(root);
    cfg.decision_vault = Some(Arc::new(tamma_connectors::vault::MemoryVault::new()));
    state.decisions = Some(Arc::new(crate::decisions::DecisionService::new(
        &cfg,
        store.clone(),
    )));
    state.secret_hooks = Some(Arc::new(SecretHooks::new(dir.path(), None)));
    let saqr = cfg.saqr_config();
    state.workflows = Some(Arc::new(
        tamma_workflows::Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap(),
    ));
    state.saqr = Some(Arc::new(SaqrHost::new(saqr, store.clone())));
    state.brain = Some(Arc::new(
        tamma_brain_client::service::BrainService::open(
            cfg.brain,
            Arc::new(tamma_brain_client::service::RefusingExecutor),
        )
        .unwrap(),
    ));
    let state = Arc::new(state);
    let peer = transport::Peer {
        principal: PrincipalId::local_user("fixture"),
        pid: Some(std::process::id()),
        consent_surface: false,
        user_session: UserSessionKind::DesktopCapability,
    };
    let worker = Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    // Hold the only blocking worker so the first poll cannot finish the peer lookup and go on
    // to queue the workflow task while this runtime is still alive. Without this, a fast peer
    // lookup let the workflow task run here, and the request reported its own params error
    // ("Missing proposal") instead of the shutdown.
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let held = worker.spawn_blocking(move || gate.recv().unwrap());
    let mut proposal = Box::pin(workflows::dispatch(
        &state,
        &peer,
        "orc.start_proposal",
        None,
    ));
    {
        let _entered = worker.enter();
        assert!(proposal.as_mut().now_or_never().is_none());
    }
    release.send(()).unwrap();
    worker.block_on(held).unwrap();
    // One blocking worker runs the peer lookup and then this barrier, in queue order.
    worker.block_on(worker.spawn_blocking(|| ())).unwrap();
    let retired = worker.handle().clone();
    worker.shutdown_background();
    let invite = tamma_saqr::qr::PairingQr {
        host_id: "fixture-host-123456".into(),
        host_signing_fingerprint: "A".repeat(43),
        host_noise_fingerprint: "B".repeat(43),
        invitation: "C".repeat(32),
        expires_at_ms: tamma_saqr::util::now_ms() + 60_000,
        routes: vec![tamma_saqr::qr::RouteHint {
            kind: tamma_saqr::routes::RouteKind::Lan,
            address: "ws://127.0.0.1:1/saqr".into(),
        }],
    };
    let mut replies: Vec<(&str, Reply<'_>)> = vec![("workflow task failed", proposal)];
    replies.extend([
        (
            "activity read task failed",
            Box::pin(activity::dispatch(
                &state,
                "activity.list",
                Some(json!({"project_id":"project"})),
            )) as Reply<'_>,
        ),
        (
            "health task failed",
            Box::pin(health::dispatch(&state, "daemon.telemetry", None)),
        ),
        (
            "usage task failed",
            Box::pin(providers::dispatch(
                &state,
                "test",
                "provider.usage.totals",
                None,
            )),
        ),
        (
            "decision record task failed",
            Box::pin(crate::decisions::dispatch(
                &state,
                "decision.jev_calls",
                Some(json!({"run_id":"run"})),
            )),
        ),
        (
            "decision credential task failed",
            Box::pin(crate::decisions::dispatch(
                &state,
                "decision.key.check",
                None,
            )),
        ),
        (
            "pre-commit check task failed",
            Box::pin(secret_hooks::dispatch(&state, "secret_hook.status", None)),
        ),
        (
            "terminal task failed",
            Box::pin(terminal::dispatch(
                &state,
                &peer,
                1,
                "pty.spawn",
                Some(json!({})),
            )),
        ),
        (
            "saqr task failed",
            Box::pin(saqr::dispatch(&state, "remote.status", None)),
        ),
        (
            "saqr task failed",
            Box::pin(saqr::dispatch(
                &state,
                "device.peer.connect",
                Some(json!({"uri":invite.encode()})),
            )),
        ),
        (
            "environment task failed",
            Box::pin(environments::dispatch(
                &state,
                "governance.environments.list",
                None,
            )),
        ),
    ]);
    let original_head = store.head().unwrap();
    let receiver = Builder::new_current_thread().enable_all().build().unwrap();
    let missing = receiver
        .block_on(brain::dispatch(&state, &peer, "brain.run.start", None))
        .unwrap_err();
    assert_eq!(missing.kind(), Some(ErrorCode::InvalidParams));
    assert!(missing.message.contains("workflow_id"), "{missing:?}");
    for (expected, mut reply) in replies {
        let error = receiver
            .block_on(std::future::poll_fn(|cx| {
                let _entered = retired.enter();
                reply.as_mut().poll(cx)
            }))
            .unwrap_err();
        assert_eq!(
            error.kind(),
            Some(ErrorCode::Internal),
            "{expected}: {error:?}"
        );
        assert_eq!(error.message, expected);
    }
    assert_eq!(store.head().unwrap(), original_head);
}

#[tokio::test]
async fn missing_optional_services_return_actionable_errors_without_creating_state() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let state = Arc::new(router::ServerState::new(
        store.clone(),
        root,
        Default::default(),
        Duration::from_secs(1),
    ));
    let peer = transport::Peer {
        principal: PrincipalId::local_user("fixture"),
        pid: Some(std::process::id()),
        consent_surface: false,
        user_session: UserSessionKind::DesktopCapability,
    };
    let head = store.head().unwrap();
    for (error, expected) in [
        (
            brain::dispatch(&state, &peer, "brain.github.status", None)
                .await
                .unwrap_err(),
            "GitHub updates are unavailable",
        ),
        (
            secret_hooks::dispatch(&state, "secret_hook.status", None)
                .await
                .unwrap_err(),
            "pre-commit check is unavailable",
        ),
        (
            crate::decisions::dispatch(&state, "decision.key.check", None)
                .await
                .unwrap_err(),
            "decision service unavailable",
        ),
    ] {
        assert_eq!(error.kind(), Some(ErrorCode::Internal));
        assert!(error.message.contains(expected));
    }
    for method in ["remote.config.set", "remote.config.get"] {
        let raw = json!({"lan":{"enabled":false}});
        let err = gateway::settings(&state, method, Some(raw))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), Some(ErrorCode::InvalidParams));
        assert!(
            err.message.contains("configuration service unavailable"),
            "{err:?}"
        );
    }
    assert_eq!(head, store.head().unwrap());
}

#[test]
fn publication_distinguishes_a_missing_document_from_a_stopped_workflow_service() {
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let cfg = crate::DaemonConfig::new(root);
    let wf = Arc::new(
        tamma_workflows::Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap(),
    );
    let source = crate::ipc::connectors::document_source(&wf);
    let missing = source("missing").unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    drop(wf);
    let down = source("missing").unwrap_err();
    assert_eq!(down.code, ErrorCode::Internal);
    assert!(down.message.contains("shutting down"));
}

#[test]
fn a_stale_lawh_answer_reports_the_task_conflict_and_leaves_the_same_card_pending() {
    use tamma_lawh::{GateResume, GateResumer};
    use tamma_workflows::test_command::TestCommandState;
    let dir = tempfile::tempdir().unwrap();
    let cfg = crate::DaemonConfig::new(StateRoot::open(dir.path()).unwrap());
    let workflow = Arc::new(
        tamma_workflows::Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap(),
    );
    let TestCommandState::Asked {
        task_id,
        bookmark_id,
    } = workflow.test_command_stage("project", dir.path()).unwrap()
    else {
        panic!("expected a test-command question");
    };
    let resumer = lawh::WorkflowGateResumer(Arc::downgrade(&workflow));
    let inbox = workflow.task_inbox(json!({})).unwrap();
    let card = &inbox["tasks"][0];
    assert_eq!(card["task_id"], task_id);
    let resume = GateResume {
        tenant_id: "tenant".into(),
        resume_id: "resume".into(),
        binding_id: "binding".into(),
        project_id: "project".into(),
        page_id: "page".into(),
        decision_id: "decision".into(),
        revision: 1,
        document_digest: "digest".into(),
        workflow_id: "run".into(),
        workflow_generation: 1,
        bookmark_id,
        task_id: task_id.clone(),
        task_revision: card["revision"].as_i64().unwrap() + 1,
        option_id: "reject".into(),
        response: "reject".into(),
        receipt: json!({"deciders":["person"]}),
    };
    let delivery = resumer.resume(&resume).unwrap();
    assert_eq!(
        delivery,
        json!({"outcome":"superseded","taskId":task_id,"code":"TASK.REVISION.CONFLICT"})
    );
    let current = workflow.task_inbox(json!({})).unwrap();
    assert_eq!(current["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(current["tasks"][0]["task_id"], task_id);
    assert_eq!(current["tasks"][0]["revision"], card["revision"]);
    assert_eq!(current["tasks"][0]["state"], "pending");
    assert!(workflow.test_command_answer(dir.path()).unwrap().is_none());
    drop(workflow);
    assert_eq!(
        resumer.resume(&resume).unwrap_err(),
        "LAWH.GATE.RUNTIME_UNAVAILABLE"
    );
}
