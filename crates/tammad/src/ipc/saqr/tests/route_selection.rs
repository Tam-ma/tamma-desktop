use super::super::{pick_peer_route, rpc_error};
use serde_json::json;
use tamma_core::ErrorCode;
use tamma_saqr::qr::{PairingQr, RouteHint};
use tamma_saqr::routes::RouteKind;
use tamma_saqr::{ErrorKind, SaqrError};

#[test]
fn peer_pairing_selects_the_explicit_route_or_the_best_advertised_direct_route() {
    let mut qr = PairingQr {
        host_id: "fixture".into(),
        host_signing_fingerprint: String::new(),
        host_noise_fingerprint: String::new(),
        invitation: String::new(),
        expires_at_ms: 1,
        routes: vec![],
    };
    for kind in RouteKind::ALL {
        let address = format!("wss://{}.example.invalid", kind.hint_code());
        qr.routes = vec![RouteHint {
            kind,
            address: address.clone(),
        }];
        match kind {
            RouteKind::Lan | RouteKind::Tailscale | RouteKind::Tunnel => {
                assert_eq!(pick_peer_route(&qr, None).unwrap(), address)
            }
            RouteKind::Relay => assert_eq!(
                pick_peer_route(&qr, None).unwrap_err().data.unwrap()["code"],
                tamma_saqr::codes::ROUTE_UNAVAILABLE
            ),
        }
    }
    qr.routes = [
        (RouteKind::Tunnel, "wss://tunnel.invalid"),
        (RouteKind::Tailscale, "ws://tail.invalid"),
        (RouteKind::Lan, "http://unused.invalid"),
        (RouteKind::Lan, "ws://local.invalid"),
    ]
    .into_iter()
    .map(|(kind, r)| RouteHint {
        kind,
        address: r.into(),
    })
    .collect();
    assert_eq!(
        pick_peer_route(&qr, Some(" ")).unwrap(),
        "ws://local.invalid"
    );
    assert_eq!(
        pick_peer_route(&qr, Some(" wss://chosen.invalid ")).unwrap(),
        "wss://chosen.invalid"
    );
    for invalid in [
        "http://wrong.invalid".to_owned(),
        format!("ws://{}", "a".repeat(252)),
    ] {
        assert_eq!(
            pick_peer_route(&qr, Some(&invalid)).unwrap_err().kind(),
            Some(ErrorCode::InvalidParams)
        );
    }
}

#[test]
fn remote_error_categories_and_details_survive_rpc_serialization() {
    for kind in [
        ErrorKind::Invalid,
        ErrorKind::Unauthenticated,
        ErrorKind::Forbidden,
        ErrorKind::NotFound,
        ErrorKind::Conflict,
        ErrorKind::Expired,
        ErrorKind::RateLimited,
        ErrorKind::Internal,
    ] {
        let expected = match kind {
            ErrorKind::Invalid => ErrorCode::InvalidParams,
            ErrorKind::Unauthenticated | ErrorKind::Forbidden | ErrorKind::Expired => {
                ErrorCode::InvalidRequest
            }
            ErrorKind::NotFound => ErrorCode::NotFound,
            ErrorKind::Conflict => ErrorCode::Conflict,
            ErrorKind::RateLimited => ErrorCode::Overloaded,
            ErrorKind::Internal => ErrorCode::Internal,
        };
        let error = SaqrError::new(kind, "TEST.DETAIL", "fixture diagnostic");
        let simple = rpc_error(error.clone());
        assert_eq!(simple.kind(), Some(expected));
        assert_eq!(simple.data, Some(json!({"code":"TEST.DETAIL"})));
        let rich = rpc_error(error.with_data(json!({"preview":7})));
        let wire = serde_json::to_value(rich).unwrap();
        assert_eq!(wire["code"], expected.code());
        assert_eq!(wire["message"], "fixture diagnostic");
        assert_eq!(
            wire["data"],
            json!({"code":"TEST.DETAIL","details":{"preview":7}})
        );
    }
}

#[test]
fn outbox_replay_keeps_the_first_valid_event() {
    use super::super::{event_subject, store_sink};
    use tamma_saqr::SaqrEvent;
    use tamma_store::{EventQuery, Store, StoreConfig};

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(
        &dir.path().join("events.db"),
        &dir.path().join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let start = store.head().unwrap();
    let sink = store_sink(store.clone());
    let mut event = SaqrEvent {
        key: tamma_core::CommandId::generate().to_string(),
        event_type: "THREAD.STATE.CHANGED".into(),
        payload: json!({"state":"waiting"}),
        tags: vec![("threadId".into(), "invoice".into())],
    };
    sink(&event).unwrap();
    sink(&event).unwrap();
    event.payload["state"] = json!("other");
    sink(&event).unwrap();
    event.key = "invalid".into();
    sink(&event).unwrap();
    event.key = tamma_core::CommandId::generate().to_string();
    event.tags[0].0.clear();
    sink(&event).unwrap();
    event.tags.clear();
    event.event_type.clear();
    sink(&event).unwrap();
    let history = store.read_page(&EventQuery::after(start)).unwrap();
    assert_eq!(history.events.len(), 1);
    assert_eq!(history.events[0].payload["state"], "waiting");
    assert_eq!(
        event_subject(&history.events[0]),
        json!({"kind":"thread","id":"invoice"})
    );
}

#[test]
#[ignore = "BUG: the Saqr outbox acknowledges an unwritten event when its store writer has stopped"]
fn a_closed_writer_leaves_the_saqr_outbox_event_pending_for_retry() {
    use super::super::store_sink;
    use tamma_store::{Store, StoreConfig};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(
        &dir.path().join("events.db"),
        &dir.path().join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let sink = store_sink(store.clone());
    store.shutdown();
    let event = tamma_saqr::SaqrEvent {
        key: tamma_core::CommandId::generate().to_string(),
        event_type: "THREAD.STATE.CHANGED".into(),
        payload: json!({"state":"waiting"}),
        tags: vec![],
    };
    assert!(
        sink(&event).is_err(),
        "the outbox must retain this event until it can be stored"
    );
}

#[tokio::test]
async fn offline_or_rejected_remote_requests_never_publish_an_acceptance_receipt() {
    use super::super::{ServerState, StoreExecutor};
    use std::sync::{Arc, OnceLock};
    use tamma_saqr::{CommandExecutor, Origin, RemoteCommand};
    use tamma_store::Store;
    use tamma_workflows::{Workflows, WorkflowsConfig};
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let build_state = || {
        ServerState::new(
            store.clone(),
            root.clone(),
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(1),
        )
    };
    let command = |method: &str, params| RemoteCommand {
        device_id: "fixture-device".into(),
        device_label: "Fixture computer".into(),
        command_id: tamma_core::CommandId::generate().to_string(),
        method: method.into(),
        params,
        origin: Origin::Held,
        generation: 1,
    };
    let state = Arc::new(build_state());
    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    let executor = StoreExecutor(store.clone(), cell);
    let head = store.head().unwrap();
    assert_eq!(
        executor
            .execute(&command("remote.ping", json!({})))
            .unwrap()["ok"],
        true
    );
    for method in ["thread.list", "thread.read", "workflow.list", "quota.read"] {
        let error = executor.execute(&command(method, json!({}))).unwrap_err();
        assert_eq!(error.code, tamma_saqr::codes::COMMAND_FAILED);
        assert_eq!(error.message, "service unavailable");
    }
    drop(state);
    let error = executor
        .execute(&command("remote.ping", json!({})))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Internal);
    assert!(error.message.contains("shutting down"));

    let mut state = build_state();
    state.workflows = Some(Arc::new(
        Workflows::open(
            WorkflowsConfig::new(dir.path().join("workflows"), state.agent_pids.clone()),
            tamma_workflows::null_sink(),
        )
        .unwrap(),
    ));
    let state = Arc::new(state);
    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    let executor = StoreExecutor(store.clone(), cell);
    for (method, params) in [
        ("task.respond", json!(null)),
        (
            "task.respond",
            json!({"task_id":"missing","response":"accept"}),
        ),
        ("workflow.read", json!({"workflow_id":"missing"})),
    ] {
        let error = executor.execute(&command(method, params)).unwrap_err();
        assert_eq!(error.code, tamma_saqr::codes::COMMAND_FAILED);
        assert!(!error.message.is_empty());
    }
    let list = executor
        .execute(&command("workflow.list", json!({})))
        .unwrap();
    assert_eq!(list["workflows"], json!([]));
    assert_eq!(store.head().unwrap(), head);
}
