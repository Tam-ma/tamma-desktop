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
    state.threads = Some(Arc::new(
        tamma_threads::Threads::open(
            tamma_threads::ThreadsConfig::for_state_root(&root),
            tamma_threads::null_sink(),
        )
        .unwrap(),
    ));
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
    for (field, message) in [
        ("command", "commandId must be a UUIDv7"),
        ("principal", "invalid remote principal"),
    ] {
        let mut request = command("remote.ping", json!({}));
        if field == "command" {
            request.command_id.clear();
        } else {
            request.device_id = "x".repeat(1024);
        }
        assert_eq!(executor.execute(&request).unwrap_err().message, message);
    }
    for (method, params) in [
        ("peer.message.deliver", json!(null)),
        ("peer.message.deliver", json!({})),
        ("peer.message.reply", json!({})),
        ("peer.message.ack", json!({})),
        ("thread.read", json!({"thread_id":"missing"})),
        ("orc.stop", json!({"thread_id":"missing"})),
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

#[tokio::test]
async fn incomplete_pairing_reports_recoverable_errors_and_removes_only_expired_attempts() {
    use super::super::{dispatch, PendingPeerPair, SaqrHost, ServerState};
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut state = Arc::new(ServerState::new(
        store.clone(),
        root.clone(),
        Default::default(),
        std::time::Duration::from_secs(1),
    ));
    let unavailable = dispatch(&state, "remote.status", None).await.unwrap_err();
    assert_eq!(unavailable.kind(), Some(ErrorCode::Internal));
    let host = Arc::new(SaqrHost::new(
        crate::DaemonConfig::new(root).saqr,
        store.clone(),
    ));
    Arc::get_mut(&mut state).unwrap().saqr = Some(host.clone());
    for (method, message) in [
        ("device.peer.connect", "Paste a pairing link first."),
        ("device.peer.complete", "pairingId is required"),
    ] {
        let err = dispatch(&state, method, None).await.unwrap_err();
        assert_eq!(err.kind(), Some(ErrorCode::InvalidParams));
        assert_eq!(err.message, message);
    }
    for (id, expiry) in [("live", u64::MAX), ("expired", 0)] {
        host.pending_peer_pairs.lock().unwrap().insert(
            id.into(),
            PendingPeerPair {
                keys: tamma_saqr::keys::DeviceKeys::generate(),
                remote_host_id: "test-host".into(),
                remote_noise_public: tamma_saqr::keys::DeviceKeys::generate().noise_public(),
                route: String::new(),
                relay_handle: String::new(),
                sas: "ABCD".into(),
                expires_at: expiry,
            },
        );
    }
    let head = store.head().unwrap();
    for (id, code) in [
        ("live", tamma_saqr::codes::SAS_MISMATCH),
        ("expired", tamma_saqr::codes::INVITATION_EXPIRED),
        ("expired", tamma_saqr::codes::REQUEST_UNKNOWN),
    ] {
        let err = dispatch(
            &state,
            "device.peer.complete",
            Some(json!({"pairingId": id, "sas": "WXYZ"})),
        )
        .await
        .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], code);
    }
    let err = dispatch(
        &state,
        "device.peer.complete",
        Some(json!({"pairingId":"live", "sas":"ABCD"})),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.data.unwrap()["code"],
        tamma_saqr::codes::ROUTE_UNAVAILABLE
    );
    assert!(host.pending_peer_pairs.lock().unwrap().contains_key("live"));
    assert_eq!(store.head().unwrap(), head);
    assert!(!host.provisioned());
}

#[tokio::test]
async fn readers_report_store_outages_and_replay_the_same_committed_record_after_repair() {
    use crate::ipc::{health, native, providers, router::ServerState, saqr::StoreExecutor};
    use std::sync::{Arc, OnceLock};
    use tamma_computer_use::AuditEvent;
    use tamma_core::{CommandId, ErrorCode, StateRoot};
    use tamma_saqr::{CommandExecutor, Origin, RemoteCommand};
    use tamma_store::Store;
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let mut cfg = crate::DaemonConfig::new(root.clone());
    cfg.decision_vault = Some(Arc::new(tamma_connectors::vault::MemoryVault::new()));
    let mut state = ServerState::new(
        store.clone(),
        root,
        Default::default(),
        std::time::Duration::from_secs(1),
    );
    state.decisions = Some(Arc::new(
        crate::decisions::DecisionService::new(&cfg, store.clone()).with_benchmark(true),
    ));
    let state = Arc::new(state);
    let registry = Arc::new(OnceLock::new());
    registry.set(Arc::downgrade(&state)).unwrap();
    let remote = StoreExecutor(store.clone(), registry);
    let resume = RemoteCommand {
        device_id: "fixture".into(),
        device_label: "Fixture".into(),
        command_id: CommandId::generate().to_string(),
        method: "events.resume".into(),
        params: json!({"storeId":store.store_id()}),
        origin: Origin::Held,
        generation: 1,
    };
    let proof = native::ConsentProof::mint(dir.path()).unwrap();
    assert_eq!(format!("{proof:?}"), "ConsentProof(minted)");
    assert_eq!(
        format!("{:?}", native::ConsentProof::default()),
        "ConsentProof(none)"
    );
    let sink = native::store_sink(store.clone());
    sink(&AuditEvent::new(
        "THREAD.STATE.CHANGED",
        json!({"state":"waiting"}),
    ))
    .unwrap();
    let decision =
        || crate::decisions::dispatch(&state, "decision.jev_calls", Some(json!({"run_id":"run"})));
    let usage = || providers::dispatch(&state, "provider.usage.turns", None);
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    let original_head = store.head().unwrap();
    db.execute_batch("ALTER TABLE dcb_events RENAME TO events_offline")
        .unwrap();
    for error in [
        health::dispatch(&state, "daemon.telemetry", None)
            .await
            .unwrap_err(),
        usage().await.unwrap_err(),
        decision().await.unwrap_err(),
    ] {
        assert_eq!(error.kind(), Some(ErrorCode::Internal));
        assert!(error.message.contains("dcb_events"), "{}", error.message);
    }
    assert_eq!(
        remote.execute(&resume).unwrap_err().code,
        tamma_saqr::codes::COMMAND_FAILED
    );
    db.execute_batch("ALTER TABLE events_offline RENAME TO dcb_events; ALTER TABLE dcb_events RENAME COLUMN schema_version TO version_offline").unwrap();
    assert_eq!(store.head().unwrap(), original_head);
    assert_eq!(usage().await.unwrap_err().kind(), Some(ErrorCode::Internal));
    assert_eq!(
        remote.execute(&resume).unwrap_err().code,
        tamma_saqr::codes::COMMAND_FAILED
    );
    assert!(native::computer_use_history(&store).is_err());
    db.execute_batch("ALTER TABLE dcb_events RENAME COLUMN version_offline TO schema_version")
        .unwrap();
    assert_eq!(
        remote.execute(&resume).unwrap()["events"][0]["type"],
        "THREAD.STATE.CHANGED"
    );
    assert_eq!(decision().await.unwrap()["run_id"], "run");
    assert_eq!(usage().await.unwrap()["total_matching"], 0);
    assert_eq!(store.head().unwrap(), original_head);
}

#[tokio::test]
async fn a_worker_failure_keeps_an_unsent_reply_out_of_the_delivery_history() {
    use super::super::{peer_complete, SaqrHost, SaqrPeerTransport};
    use tamma_workflows::orc::peer::{PeerReplyEnvelope, PeerTransport, RemoteDelivery};
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let cfg = crate::DaemonConfig::new(root).saqr;
    let host = std::sync::Arc::new(SaqrHost::new(cfg, store.clone()));
    let raw = json!({"pairingId":"pair-attempt","sas":"ABCD"});
    crate::test_support::poison(&host.pending_peer_pairs);
    assert_eq!(
        peer_complete(host.clone(), raw).await.unwrap_err().kind(),
        Some(ErrorCode::Internal)
    );
    let transport = SaqrPeerTransport::new(host.clone(), None, tokio::runtime::Handle::current());
    let (code, _) = transport.verify_peer("unknown").unwrap_err();
    let head = store.head().unwrap();
    assert!(!code.is_empty());
    crate::test_support::poison(&host.slot);
    let (code, why) = transport.verify_peer("unknown").unwrap_err();
    let result = transport.send_reply(&PeerReplyEnvelope {
        message_id: "message".into(),
        from_project_id: "local".into(),
        from_computer: "fixture".into(),
        to_project_id: "other".into(),
        to_device_id: "unknown".into(),
        reply: "private fixture reply".into(),
        metadata: json!({}),
        replied_at: "2026-10-25T12:00:00Z".into(),
    });
    assert_eq!(result, RemoteDelivery::Refused { code, reason: why });
    assert_eq!(store.head().unwrap(), head);
    let debug = format!("{transport:?}");
    assert!(debug.contains("SaqrHost"));
    assert!(!debug.contains("private fixture reply"));
}

#[test]
fn an_ack_uses_the_receivers_timestamp_or_the_authenticated_commit_time() {
    use super::super::receipt_time;
    let recorded = "2026-12-01T12:00:00Z";
    assert_eq!(
        receipt_time(&json!({"result":{"acked_at": recorded},"committedAt":0})).as_deref(),
        Some(recorded)
    );
    assert_eq!(
        receipt_time(&json!({"committedAt": 1234})).as_deref(),
        Some("1970-01-01T00:00:01.234Z")
    );
    assert!(receipt_time(&json!({"result":{}, "committedAt":"unknown"})).is_none());
}
