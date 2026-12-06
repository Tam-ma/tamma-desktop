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

#[test]
fn a_pairing_link_labels_an_unnamed_computer() {
    assert_eq!(super::super::computer_label(None), "This computer");
    assert_eq!(
        super::super::computer_label(Some("Studio".into())),
        "Studio"
    );
}

#[test]
fn a_missing_relay_pairing_key_reaches_the_sender_as_a_repair_request() {
    use super::super::{relay_auth, saqr_failure, PeerWire};
    let dir = tempfile::tempdir().unwrap();
    let saqr = tamma_saqr::Saqr::open(
        tamma_saqr::SaqrConfig::new(dir.path()),
        tamma_saqr::null_sink(),
    )
    .unwrap();
    let failure = std::cell::RefCell::new(None);
    let transport =
        relay_auth(&saqr, "never-paired", "https://relay.invalid", &failure).unwrap_err();
    let diagnostic = failure.into_inner().unwrap();
    assert_eq!(transport.to_string(), diagnostic.message);
    assert!(
        matches!(saqr_failure(&diagnostic),PeerWire::NeedsUser(code) if code==tamma_saqr::codes::DEVICE_REPAIR_REQUIRED)
    );
}

/// A not-done run's open work (plan task names, the requests in their words, the acceptance
/// criteria's wording) stays on this computer: a paired computer's `inbox.list` reads the
/// question's ids and closed codes only.
#[tokio::test]
async fn a_paired_computers_inbox_carries_no_open_work_of_a_run_that_is_not_done() {
    use super::super::{ServerState, StoreExecutor};
    use std::sync::{Arc, OnceLock};
    use tamma_saqr::{CommandExecutor, Origin, RemoteCommand};
    use tamma_workflows::{Workflows, WorkflowsConfig};
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut state = ServerState::new(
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
    let subject = json!({
        "kind": "not_done",
        "failed_checks": ["tasks", "acceptance"],
        "needs_confirmation": false,
        "confirm_completion": false,
        "open": {"tasks": ["P2 Backoff"], "acceptance": ["AC-2: Admins receive the file by mail"]},
    });
    let db = rusqlite::Connection::open(dir.path().join("workflows/workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
            subject_revision, attempt, request, response_schema, opened_at)
         VALUES ('bm-nd', 'wf-nd', 1, 'user_escalation', 'not_done', 'check', 1, '{}',
            'not-done/v1', '2026-12-05T00:00:00Z')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO tasks (task_id, bookmark_id, kind, workflow_id, issue_id, project_id, title,
            summary, subject, action_key, reason, severity, revision, state, created_at, updated_at)
         VALUES ('task-nd', 'bm-nd', 'escalation', 'wf-nd', '', 'shop', 'Not done: tasks, acceptance',
            'Not done: tasks, acceptance.', ?1, 'platform-task:workflow.control',
            'Not done: tasks, acceptance', 'always_escalate', 1, 'pending',
            '2026-12-05T00:00:00Z', '2026-12-05T00:00:00Z')",
        [subject.to_string()],
    )
    .unwrap();
    let state = Arc::new(state);
    // This computer's own inbox still names the open work.
    let local = state
        .workflows
        .as_ref()
        .unwrap()
        .task_inbox(json!({}))
        .unwrap();
    assert_eq!(local["tasks"][0]["subject"]["open"], subject["open"]);

    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    let executor = StoreExecutor(store.clone(), cell);
    let inbox = executor
        .execute(&RemoteCommand {
            device_id: "fixture-device".into(),
            device_label: "Fixture computer".into(),
            command_id: tamma_core::CommandId::generate().to_string(),
            method: "inbox.list".into(),
            params: json!({}),
            origin: Origin::Held,
            generation: 1,
        })
        .unwrap();
    let task = &inbox["tasks"][0];
    assert_eq!(task["task_id"], "task-nd", "{inbox}");
    assert_eq!(
        task["subject"]["failed_checks"],
        json!(["tasks", "acceptance"])
    );
    assert!(task["subject"].get("open").is_none(), "{inbox}");
    let text = inbox.to_string();
    assert!(
        !text.contains("Admins receive") && !text.contains("Backoff"),
        "{text}"
    );
}
