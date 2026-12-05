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
    state.workflows = Some(Arc::new(
        tamma_workflows::Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap(),
    ));
    state.saqr = Some(Arc::new(SaqrHost::new(cfg.saqr, store.clone())));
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
    // One blocking worker runs both the peer lookup and this barrier in queue order.
    worker.block_on(worker.spawn_blocking(|| ())).unwrap();
    let retired = worker.handle().clone();
    worker.shutdown_background();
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
            Box::pin(providers::dispatch(&state, "provider.usage.totals", None)),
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
