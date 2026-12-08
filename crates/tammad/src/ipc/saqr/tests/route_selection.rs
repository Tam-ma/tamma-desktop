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
    let mut config = crate::DaemonConfig::new(root.clone()).providers;
    config.ambient = tamma_providers::AmbientEnv::Fixed(Vec::new());
    config.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    let providers = Arc::new(
        tamma_providers::ProviderHub::open(
            config,
            tamma_providers::events::null_sink(),
            state.agent_pids.clone(),
        )
        .unwrap(),
    );
    providers
        .register(
            serde_json::from_value(json!({"instance_id":"fixture","driver":"claude","account_home":"isolated","models":["opus"]}))
                .unwrap(),
        )
        .unwrap();
    state.providers = Some(providers);
    state.workflows_use_accounts = true;
    let state = Arc::new(state);
    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    let executor = StoreExecutor(store.clone(), cell);
    let unknown_quota = executor
        .execute(&command("quota.read", json!({"account_id":"absent"})))
        .unwrap_err();
    assert_eq!(unknown_quota.code, tamma_saqr::codes::COMMAND_FAILED);
    assert!(
        unknown_quota.message.contains("absent"),
        "{unknown_quota:?}"
    );
    let unranked = executor
        .execute(&command("orc.prompt", json!({"message":"Plan this work"})))
        .unwrap_err();
    assert_eq!(unranked.code, tamma_saqr::codes::COMMAND_FAILED);
    assert_eq!(
        unranked.message,
        tamma_providers::roles::NEEDS_RANKING_MESSAGE
    );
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

    let threads = state.threads.as_ref().unwrap();
    let thread_id = threads
        .call(
            "thread.create",
            "desktop",
            json!({"title":"Remote delivery"}),
        )
        .unwrap()["thread_id"]
        .clone();
    let params = json!({"thread_id":thread_id});
    let database = rusqlite::Connection::open(root.path().join("threads/threads.sqlite")).unwrap();
    database
        .execute_batch("ALTER TABLE thread_transcript RENAME TO offline_transcript")
        .unwrap();
    let unreadable = executor
        .execute(&command("thread.read", params.clone()))
        .unwrap_err();
    assert_eq!(unreadable.code, tamma_saqr::codes::COMMAND_FAILED);
    assert!(threads
        .call("thread.get", "desktop", params.clone())
        .is_ok());
    database
        .execute_batch("ALTER TABLE offline_transcript RENAME TO thread_transcript")
        .unwrap();

    let mut unlabeled = command("orc.stop", json!({"thread_id":thread_id}));
    unlabeled.device_id.clear();
    assert_eq!(
        executor.execute(&unlabeled).unwrap_err().message,
        "invalid device tag"
    );
    assert_eq!(store.head().unwrap(), head);

    // The thread committed the message before the independent acceptance store failed.
    let outage_dir = tempfile::tempdir().unwrap();
    let outage_root = tamma_core::StateRoot::open(outage_dir.path()).unwrap();
    let outage = Store::open(&outage_root, Default::default()).unwrap();
    let offline = StoreExecutor(outage.clone(), executor.1.clone());
    outage.shutdown();
    let send = command(
        "orc.prompt",
        json!({"thread_id":thread_id, "text":"Review the plan"}),
    );
    let rejected = offline.execute(&send).unwrap_err();
    assert_eq!(rejected.kind, ErrorKind::Conflict);
    assert_eq!(rejected.message, "store is shut down");
    let journal = rusqlite::Connection::open(store.db_path()).unwrap();
    journal
        .execute_batch(
            "CREATE TRIGGER journal_offline BEFORE INSERT ON dcb_events
        BEGIN SELECT RAISE(ABORT, 'temporary journal failure'); END;",
        )
        .unwrap();
    let failure = executor.execute(&send).unwrap_err();
    assert_eq!(failure.kind, ErrorKind::Internal);
    assert_eq!(failure.message, "store append failed");
    journal
        .execute_batch("DROP TRIGGER journal_offline")
        .unwrap();
    assert_eq!(store.head().unwrap(), head);
    executor.execute(&send).unwrap();
    let committed_head = store.head().unwrap();
    assert_eq!(committed_head.get(), head.get() + 1);
    executor.execute(&send).unwrap();
    assert_eq!(store.head().unwrap(), committed_head);
    let thread = executor.execute(&command("thread.read", params)).unwrap();
    assert_eq!(thread["messages"].as_array().unwrap().len(), 1);
    assert_eq!(thread["messages"][0]["text"], "Review the plan");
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
        crate::DaemonConfig::new(root).saqr_config(),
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
                remote_host_keys: tamma_saqr::keys::VerifiedHostKeys {
                    signing: [1; 32],
                    noise: tamma_saqr::keys::DeviceKeys::generate().noise_public(),
                },
                route: String::new(),
                offer: json!({}),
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
    let usage = || providers::dispatch(&state, "test", "provider.usage.turns", None);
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
    let cfg = crate::DaemonConfig::new(root).saqr_config();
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

#[test]
fn a_pairing_link_labels_the_computer_by_its_setting_never_its_os_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut cfg = crate::DaemonConfig::new(root).saqr_config();
    cfg.root_key = Some(std::sync::Arc::new(
        tamma_saqr::MemoryRootKeyStore::default(),
    ));
    let host = super::super::SaqrHost::new(cfg, store.clone());
    // What `device.peer.connect` sends as this computer's label, and the remote `device.list`
    // `hostName`: the generic default until the person names the computer.
    assert_eq!(host.host_label(), "This computer");
    let svc = host.runtime().unwrap();
    assert_eq!(
        svc.call("device.list", json!({})).unwrap()["hostName"],
        "This computer"
    );
    host.set_host_label(Some(" Studio ".into()));
    assert_eq!(host.host_label(), "Studio");
    assert_eq!(
        svc.call("device.list", json!({})).unwrap()["hostName"],
        "Studio"
    );
    host.set_host_label(None);
    assert_eq!(host.host_label(), "This computer");
    store.shutdown();
}

#[test]
fn a_missing_relay_pairing_key_reaches_the_sender_as_a_repair_request() {
    use super::super::{relay_auth, saqr_failure, PeerWire};
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = tamma_saqr::SaqrConfig::new(dir.path());
    cfg.root_key = Some(std::sync::Arc::new(
        tamma_saqr::MemoryRootKeyStore::default(),
    ));
    let saqr = tamma_saqr::Saqr::open(cfg, tamma_saqr::null_sink()).unwrap();
    let failure = std::cell::RefCell::new(None);
    let transport =
        relay_auth(&saqr, "never-paired", "https://relay.invalid", &failure).unwrap_err();
    let diagnostic = failure.into_inner().unwrap();
    assert_eq!(transport.to_string(), diagnostic.message);
    assert!(
        matches!(saqr_failure(&diagnostic),PeerWire::NeedsUser(code) if code==tamma_saqr::codes::DEVICE_REPAIR_REQUIRED)
    );
}

/// A daemon with a workflows store, the Saqr executor a paired computer's commands go through,
/// and the store's database to put a run's rows in.
struct Paired {
    _dir: tempfile::TempDir,
    state: std::sync::Arc<super::super::ServerState>,
    executor: super::super::StoreExecutor,
    db: rusqlite::Connection,
}

fn paired() -> Paired {
    use std::sync::{Arc, OnceLock};
    use tamma_workflows::{Workflows, WorkflowsConfig};
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut state = super::super::ServerState::new(
        store.clone(),
        root.clone(),
        tokio_util::sync::CancellationToken::new(),
        std::time::Duration::from_secs(1),
    );
    state.workflows = Some(Arc::new(
        Workflows::open(
            WorkflowsConfig::new(dir.path().join("workflows"), state.agent_pids.clone()),
            tamma_workflows::null_sink(),
        )
        .unwrap(),
    ));
    let db = rusqlite::Connection::open(dir.path().join("workflows/workflows.sqlite")).unwrap();
    let state = Arc::new(state);
    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    Paired {
        _dir: dir,
        executor: super::super::StoreExecutor(store, cell),
        state,
        db,
    }
}

impl Paired {
    /// This computer's own workflows service.
    fn local(&self) -> &tamma_workflows::Workflows {
        self.state.workflows.as_deref().unwrap()
    }

    /// What a paired computer's `method` returns, through the real Saqr executor.
    fn remote(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        use tamma_saqr::{CommandExecutor, Origin, RemoteCommand};
        self.executor
            .execute(&RemoteCommand {
                device_id: "fixture-device".into(),
                device_label: "Fixture computer".into(),
                command_id: tamma_core::CommandId::generate().to_string(),
                method: method.into(),
                params,
                origin: Origin::Held,
                generation: 1,
            })
            .unwrap()
    }

    /// A waiting run `workflow_id` with stages `graph` and stage outputs `outputs`.
    fn run(&self, workflow_id: &str, graph: serde_json::Value, outputs: &serde_json::Value) {
        self.db
            .execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, created_at, updated_at)
                 VALUES (?1, 'adl.issue-to-pr', 1, 'issue-1', 'shop', 'corr-1', 'waiting', 0, 1,
                    0, '{}', ?2, '{}', ?3, '2026-12-05T00:00:00Z', '2026-12-05T00:00:00Z')",
                rusqlite::params![workflow_id, graph.to_string(), outputs.to_string()],
            )
            .unwrap();
    }

    /// A pending task of `kind` on `bookmark`, whose request is `request`.
    fn pending_task(
        &self,
        task: &str,
        kind: &str,
        subject: &serde_json::Value,
        summary: &str,
        request: &serde_json::Value,
    ) {
        self.db
            .execute(
                "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
                    subject_revision, attempt, request, response_schema, opened_at)
                 VALUES ('bm-' || ?1, 'wf-done', 1, 'user_escalation', ?2, 'check', 1, ?3,
                    'fixture/v1', '2026-12-05T00:00:00Z')",
                rusqlite::params![task, kind, request.to_string()],
            )
            .unwrap();
        self.db
            .execute(
                "INSERT INTO tasks (task_id, bookmark_id, kind, workflow_id, issue_id, project_id,
                    title, summary, subject, action_key, reason, severity, revision, state,
                    created_at, updated_at)
                 VALUES (?1, 'bm-' || ?1, ?2, 'wf-done', '', 'shop', ?3, ?3, ?4,
                    'platform-task:workflow.control', ?3, 'always_escalate', 1, 'pending',
                    '2026-12-05T00:00:00Z', '2026-12-05T00:00:00Z')",
                rusqlite::params![task, kind, summary, subject.to_string()],
            )
            .unwrap();
    }
}

/// A not-done run's open work stays on this computer: a paired computer's `inbox.list` reads
/// the question's ids, closed codes and summary, never its `open` list, so the acceptance
/// criteria's wording (which only that list names) does not leave.
#[tokio::test]
async fn a_paired_computers_inbox_carries_no_open_work_of_a_run_that_is_not_done() {
    let paired = paired();
    let subject = json!({
        "kind": "not_done",
        "failed_checks": ["tasks", "acceptance"],
        "needs_confirmation": false,
        "confirm_completion": false,
        "open": {"tasks": ["P2 Backoff"], "acceptance": ["AC-2: Admins receive the file by mail"]},
    });
    let summary =
        "Not done: tasks, acceptance. Fix the failing checks and check again, or stop the run.\n\
        tasks: Plan tasks not finished: P2 Backoff.\n\
        acceptance: No passing test or recorded manual check for AC-2.";
    paired.pending_task("task-nd", "escalation", &subject, summary, &json!({}));
    // This computer's own inbox names the open work.
    let local = paired.local().task_inbox(json!({})).unwrap();
    assert_eq!(local["tasks"][0]["subject"]["open"], subject["open"]);

    let inbox = paired.remote("inbox.list", json!({}));
    let task = &inbox["tasks"][0];
    assert_eq!(task["task_id"], "task-nd", "{inbox}");
    assert_eq!(
        task["subject"]["failed_checks"],
        json!(["tasks", "acceptance"])
    );
    assert!(task["subject"].get("open").is_none(), "{inbox}");
    assert!(!inbox.to_string().contains("Admins receive"), "{inbox}");
}

/// A test command card's suggested commands stay on this computer, which answers the card: a
/// paired computer's `inbox.list` gets neither the test nor the lint suggestions that
/// `task_inbox` adds to a pending card.
#[tokio::test]
async fn a_paired_computers_inbox_carries_no_test_or_lint_command_suggestions() {
    let paired = paired();
    paired.pending_task(
        "task-tc",
        tamma_workflows::test_command::KIND,
        &json!({"kind": "test_command"}),
        "Which command runs the tests?",
        &json!({
            "candidates": [["npm", "run", "test-canary"]],
            "lint_candidates": [["npm", "run", "lint-canary"]],
        }),
    );
    // The real shape this computer's inbox gives the card.
    let local = paired.local().task_inbox(json!({})).unwrap();
    let subject = &local["tasks"][0]["subject"];
    assert_eq!(
        subject["candidates"],
        json!([["npm", "run", "test-canary"]])
    );
    assert_eq!(
        subject["lint_candidates"],
        json!([["npm", "run", "lint-canary"]])
    );

    let inbox = paired.remote("inbox.list", json!({}));
    let task = &inbox["tasks"][0];
    assert_eq!(task["task_id"], "task-tc", "{inbox}");
    assert_eq!(task["subject"]["kind"], "test_command");
    assert!(!inbox.to_string().contains("canary"), "{inbox}");
}

/// A paired computer's `workflow.read` of a run that is not done gets the completion verdict and
/// each check's id, result and reason, but not the run's local evidence of done (each acceptance
/// criterion's wording, the commands run) nor any check's `open` list.
#[tokio::test]
async fn a_paired_computers_run_read_carries_no_local_evidence_or_open_work() {
    let paired = paired();
    let check = json!({
        "verdict": "not_finished",
        "checks": [
            {"id": "tasks", "ok": false, "reason": "Plan tasks not finished: P2 Backoff.", "open": ["P2 Backoff"]},
            {"id": "acceptance", "ok": false, "reason": "No passing test or recorded manual check for AC-2.", "open": ["AC-2"]},
        ],
        "asked_items": [],
        "missing_items": [],
        "summary": "Plan tasks not finished: P2 Backoff.",
    });
    let evidence = json!({
        "criteria": [
            {"id": "AC-1", "text": "Bookings move to the new room", "evidence": "test"},
            {"id": "AC-2", "text": "Admins receive the file by mail", "evidence": "none"},
        ],
        "manual_checks": [],
        "run_commands": [{"command": ["npm", "run", "seed-canary"], "state": "passed"}],
    });
    paired.run(
        "wf-done",
        json!([]),
        &json!({"completion_check": check, "done_evidence": evidence}),
    );
    // This computer reads all of it.
    let local = paired
        .local()
        .workflow_status(json!({"workflow_id": "wf-done"}))
        .unwrap();
    assert_eq!(local["outputs"]["done_evidence"], evidence);
    assert_eq!(local["completion_check"], check);

    let read = paired.remote("workflow.read", json!({"workflow_id": "wf-done"}));
    assert_eq!(read["workflow_id"], "wf-done", "{read}");
    assert!(read["outputs"].get("done_evidence").is_none(), "{read}");
    for check in [
        &read["completion_check"],
        &read["outputs"]["completion_check"],
    ] {
        assert_eq!(check["verdict"], "not_finished", "{read}");
        let checks = check["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 2);
        assert!(checks.iter().all(|c| c.get("open").is_none()), "{read}");
        assert_eq!(checks[1]["id"], "acceptance");
        assert_eq!(checks[1]["ok"], false);
        assert_eq!(
            checks[1]["reason"],
            "No passing test or recorded manual check for AC-2."
        );
    }
    let text = read.to_string();
    assert!(
        !text.contains("Admins receive")
            && !text.contains("move to the new room")
            && !text.contains("canary"),
        "{text}"
    );
}

/// The repair review a completion check hands back, as the engine builds it from the run's
/// local evidence (`engine.rs`, completion remediation).
fn repair_review() -> serde_json::Value {
    json!({
        "verdict": "request_changes",
        "summary": "The result did not pass completion. Fix the flagged gaps and preserve the rest of the delivery.",
        "issues": [{"id": "check-acceptance", "severity": "blocking", "description": "No passing test or recorded manual check for AC-2."}],
        "evidence": {
            "excerpts": [{"file": "test/mail.test.ts", "text": "expect(sent).toBe(true) // canary"}],
            "criteria": [{"id": "AC-2", "text": "Admins receive the file by mail", "evidence": "none"}],
            "run_commands": [{"command": ["npm", "run", "seed-canary"], "state": "passed"}],
            "visual_findings": null,
        },
    })
}

/// While a completion repair is pending, and after its fix round, the Implement stage's review
/// carries the criteria's wording from the local evidence. A paired computer's `workflow.read`
/// gets each review's verdict and issues, not its evidence.
#[tokio::test]
async fn a_paired_computers_run_read_carries_no_evidence_in_a_pending_or_past_repair_review() {
    let paired = paired();
    let graph = json!([{"kind": "implement", "stage_id": "implement", "plan_stage": "plan", "test_spec_stage": "test_spec"}]);
    let outputs = json!({
        "implement": {
            "review_round": 2,
            "pending_review_id": "completion-repair-3",
            "pending_review": repair_review(),
            "previous_review": repair_review(),
        },
        "completion_remediation": {"target": "implement", "source_generation": 1},
    });
    paired.run("wf-repair", graph, &outputs);
    let local = paired
        .local()
        .workflow_status(json!({"workflow_id": "wf-repair"}))
        .unwrap();
    assert_eq!(local["stages"][0]["kind"], "implement", "{local}");
    assert_eq!(local["outputs"]["implement"], outputs["implement"]);

    let read = paired.remote("workflow.read", json!({"workflow_id": "wf-repair"}));
    let implement = &read["outputs"]["implement"];
    for review in [&implement["pending_review"], &implement["previous_review"]] {
        assert_eq!(review["verdict"], "request_changes", "{read}");
        assert_eq!(review["issues"], repair_review()["issues"]);
        assert!(review.get("evidence").is_none(), "{read}");
    }
    assert_eq!(implement["pending_review_id"], "completion-repair-3");
    let text = read.to_string();
    assert!(
        !text.contains("Admins receive") && !text.contains("canary"),
        "{text}"
    );
}

/// A run with no Implement stage keeps its repair review in `completion_remediation.repair`
/// for good; a paired computer's `workflow.read` gets it without its evidence.
#[tokio::test]
async fn a_paired_computers_run_read_carries_no_evidence_in_a_repair_of_a_run_without_implement() {
    let paired = paired();
    let graph =
        json!([{"kind": "effect", "stage_id": "publish", "action_key": "platform-task:publish"}]);
    let outputs = json!({
        "completion_remediation": {
            "target": "publish",
            "source_generation": 1,
            "repair": repair_review(),
        },
    });
    paired.run("wf-no-implement", graph, &outputs);
    let local = paired
        .local()
        .workflow_status(json!({"workflow_id": "wf-no-implement"}))
        .unwrap();
    assert_eq!(local["stages"][0]["kind"], "effect", "{local}");
    assert_eq!(
        local["outputs"]["completion_remediation"],
        outputs["completion_remediation"]
    );

    let read = paired.remote("workflow.read", json!({"workflow_id": "wf-no-implement"}));
    let remediation = &read["outputs"]["completion_remediation"];
    assert_eq!(remediation["target"], "publish", "{read}");
    assert_eq!(remediation["repair"]["verdict"], "request_changes");
    assert_eq!(remediation["repair"]["issues"], repair_review()["issues"]);
    assert!(remediation["repair"].get("evidence").is_none(), "{read}");
    let text = read.to_string();
    assert!(
        !text.contains("Admins receive") && !text.contains("canary"),
        "{text}"
    );
}
