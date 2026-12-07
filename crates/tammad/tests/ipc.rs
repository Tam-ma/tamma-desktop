//! D2-1 in-process integration tests against the real store and Unix socket transport.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use bytes::{BufMut, BytesMut};
use common::*;
use serde_json::{json, Value};
use tamma_core::{CommandId, ErrorCode, Hello, StateRoot, MAX_FRAME_BYTES};
use tammad::ipc::codec::encode_json;
use tammad::{Client, StartError};

fn code(err: &tammad::ClientError) -> Option<ErrorCode> {
    err.rpc().and_then(|e| e.kind())
}

#[tokio::test]
async fn hello_ping_status_round_trip() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let ack = c.ack.clone().unwrap();
    assert_eq!(ack.protocol, tamma_core::PROTOCOL_VERSION);
    assert_eq!(ack.capabilities.max_frame_bytes, MAX_FRAME_BYTES);
    assert_eq!(ack.capabilities.replay_window, 128);
    assert_eq!(ack.store_id, daemon.info.store_id);

    assert_eq!(
        c.call("daemon.ping", json!({})).await.unwrap()["pong"],
        true
    );
    let status = c.call("daemon.status", json!({})).await.unwrap();
    assert_eq!(status["pid"], std::process::id());
    assert_eq!(status["head"], "0", "seqs are decimal strings on the wire");
    assert_eq!(status["connections"], 1);
    assert_eq!(status["store"]["checkpoint_busy"], 0);

    let err = c.call("no.such.method", json!({})).await.unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::MethodNotFound));
    let err = c.call("daemon.hello", json!({})).await.unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidRequest));
    daemon.shutdown().await;
}

#[tokio::test]
async fn ping_echoes_a_null_id_and_ignores_an_omitted_id() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    for request in [
        br#"{"jsonrpc":"2.0","method":"daemon.ping"}"#.as_slice(),
        br#"{"jsonrpc":"2.0","method":"daemon.ping","id":null}"#,
        br#"{"jsonrpc":"2.0","method":"daemon.ping","id":"next"}"#,
    ] {
        c.send_raw(&encode_json(request).unwrap()).await.unwrap();
    }
    for id in [Value::Null, json!("next")] {
        let response = c.read_response().await.unwrap();
        assert_eq!(response.id, id);
        assert_eq!(response.result.unwrap()["pong"], true);
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn local_access_policy_unix_modes() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let home = Home::new();
    let daemon = home.start().await;
    let meta = std::fs::symlink_metadata(daemon.endpoint()).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let root_mode = std::fs::metadata(home.root.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(
        root_mode & 0o777,
        0o700,
        "socket lives in a private directory"
    );
    assert!(daemon.endpoint().starts_with(home.root.path()));
    daemon.shutdown().await;
}

#[tokio::test]
async fn protocol_major_mismatch_fails_closed() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = Client::connect(daemon.endpoint()).await.unwrap();
    let mut hello = Hello::new("future-cli", "9.0.0");
    hello.protocol.major = 2;
    let err = c.hello(hello).await.unwrap_err();
    let rpc = err.rpc().unwrap();
    assert_eq!(rpc.kind(), Some(ErrorCode::ProtocolMismatch));
    assert_eq!(rpc.data.as_ref().unwrap()["supported"]["major"], 1);
    assert!(c.is_closed(WAIT).await, "connection closed after mismatch");

    // Same major, newer minor negotiates down.
    let mut c = Client::connect(daemon.endpoint()).await.unwrap();
    let mut hello = Hello::new("newer-cli", "1.9.0");
    hello.protocol.minor = 9;
    let ack = c.hello(hello).await.unwrap();
    assert_eq!(ack.protocol, tamma_core::PROTOCOL_VERSION);
    daemon.shutdown().await;
}

#[tokio::test]
async fn methods_before_hello_fail_closed() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = Client::connect(daemon.endpoint()).await.unwrap();
    let err = c.call("daemon.ping", json!({})).await.unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::HelloRequired));
    assert!(c.is_closed(WAIT).await);
    daemon.shutdown().await;
}

#[tokio::test]
async fn hello_timeout_closes_idle_connections() {
    let home = Home::new();
    let mut config = home.config();
    config.hello_timeout = Duration::from_millis(100);
    let daemon = tammad::start(config).await.unwrap();
    let mut c = Client::connect(daemon.endpoint()).await.unwrap();
    let response = c.read_response().await.unwrap();
    assert_eq!(
        response.error.unwrap().kind(),
        Some(ErrorCode::HelloRequired)
    );
    assert!(c.is_closed(WAIT).await);
    daemon.shutdown().await;
}

#[tokio::test]
async fn oversized_frame_is_rejected_from_its_header() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let mut header = BytesMut::new();
    header.put_u32((MAX_FRAME_BYTES + 1) as u32);
    header.put_u8(0x01);
    c.send_raw(&header).await.unwrap(); // no body is ever sent
    let response = c.read_response().await.unwrap();
    assert_eq!(
        response.error.unwrap().kind(),
        Some(ErrorCode::FrameTooLarge)
    );
    assert!(c.is_closed(WAIT).await);

    // The daemon is unaffected.
    let mut c2 = client(&daemon).await;
    assert!(c2.call("daemon.ping", json!({})).await.is_ok());
    daemon.shutdown().await;
}

#[tokio::test]
async fn bounded_codec_matrix() {
    let home = Home::new();
    let daemon = home.start().await;

    // Exactly 1 MiB body (kind + payload) is accepted.
    let mut c = client(&daemon).await;
    let envelope =
        json!({"jsonrpc": "2.0", "id": 7, "method": "daemon.ping", "params": {"pad": ""}});
    let base = serde_json::to_vec(&envelope).unwrap().len();
    let pad = "p".repeat(MAX_FRAME_BYTES - 1 - base);
    let request =
        json!({"jsonrpc": "2.0", "id": 7, "method": "daemon.ping", "params": {"pad": pad}});
    let bytes = serde_json::to_vec(&request).unwrap();
    assert_eq!(bytes.len() + 1, MAX_FRAME_BYTES);
    c.send_raw(&encode_json(&bytes).unwrap()).await.unwrap();
    let response = c.read_response().await.unwrap();
    assert_eq!(response.id, json!(7));
    assert!(response.error.is_none());

    // Partial writes and coalesced frames.
    let one = encode_json(br#"{"jsonrpc":"2.0","id":8,"method":"daemon.ping"}"#).unwrap();
    let two = encode_json(br#"{"jsonrpc":"2.0","id":9,"method":"daemon.ping"}"#).unwrap();
    let mut wire = one.to_vec();
    wire.extend_from_slice(&two);
    let (head, tail) = wire.split_at(3);
    c.send_raw(head).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    c.send_raw(tail).await.unwrap();
    assert_eq!(c.read_response().await.unwrap().id, json!(8));
    assert_eq!(c.read_response().await.unwrap().id, json!(9));

    // Garbage JSON after negotiation: parse error, connection stays usable.
    c.send_raw(&encode_json(b"{not json").unwrap())
        .await
        .unwrap();
    let r = c.read_response().await.unwrap();
    assert_eq!(r.error.unwrap().kind(), Some(ErrorCode::ParseError));
    assert!(c.call("daemon.ping", json!({})).await.is_ok());

    // Malformed lengths and unknown / unnegotiated kinds close the connection.
    for raw in [
        vec![0u8, 0, 0, 0],
        vec![0u8, 0, 0, 1, 1],
        vec![0u8, 0, 0, 3, 0x7f, b'{', b'}'],
        vec![0u8, 0, 0, 3, 0x02, 0xa0, 0x00], // CBOR without negotiation
    ] {
        let mut c = client(&daemon).await;
        c.send_raw(&raw).await.unwrap();
        let r = c.read_response().await.unwrap();
        assert_eq!(
            r.error.unwrap().kind(),
            Some(ErrorCode::MalformedFrame),
            "{raw:?}"
        );
        assert!(c.is_closed(WAIT).await);
    }

    // A bad frame cannot debit a handler: nothing was committed.
    let mut c = client(&daemon).await;
    assert_eq!(
        c.call("daemon.status", json!({})).await.unwrap()["head"],
        "0"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn command_submit_is_idempotent_and_detects_id_reuse() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let id = CommandId::generate();
    let params = submit_params(id, json!([task_event("t1", "wf-1")]));
    let first = c.call("command.submit", params.clone()).await.unwrap();
    assert_eq!(first["replayed"], false);
    assert_eq!(first["receipt"]["outcome"], "committed");
    assert_eq!(first["receipt"]["first_seq"], "1");

    // Retry with a new JSON-RPC request id (lost reply) — same receipt, no new event.
    let again = c.call("command.submit", params).await.unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["receipt"], first["receipt"]);

    let reuse = submit_params(id, json!([task_event("t2", "wf-1")]));
    let err = c.call("command.submit", reuse).await.unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::CommandIdReuse));

    // v4 ids are rejected: command ids must be UUIDv7.
    let bad =
        json!({"command_id": uuid::Uuid::new_v4().to_string(), "events": [task_event("t3", "w")]});
    let err = c.call("command.submit", bad).await.unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));

    // `TAMMA_AI.*` events are the daemon's own record: a client can't write one.
    let forged = submit_params(
        CommandId::generate(),
        json!([task_event("t4", "wf-1"), {
            "type": "TAMMA_AI.RUN.ENGINE",
            "payload": {"runId": "run-1", "workflowId": "issue-to-pr", "engine": "full", "requested": "full"},
            "tags": [],
        }]),
    );
    let err = c.call("command.submit", forged).await.unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));

    assert_eq!(
        c.call("daemon.status", json!({})).await.unwrap()["head"],
        "1"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn two_devices_answering_one_bookmark_yield_one_decision() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut setup = client(&daemon).await;
    setup
        .call(
            "command.submit",
            submit_params(
                CommandId::generate(),
                json!([{
                    "type": "APPROVAL.REQUEST.CREATED",
                    "payload": {"approval_id": "bm-1", "workflow_id": "wf"},
                    "tags": [{"key": "approvalId", "value": "bm-1"}],
                }]),
            ),
        )
        .await
        .unwrap();
    let observed = setup.call("daemon.status", json!({})).await.unwrap()["head"].clone();

    let respond = |decision: &str| {
        json!({
            "command_id": CommandId::generate().to_string(),
            "events": [{
                "type": "APPROVAL.RESPOND.COMPLETED",
                "payload": {"approval_id": "bm-1", "status": decision},
                "tags": [{"key": "approvalId", "value": "bm-1"}],
            }],
            "boundary": {
                "selectors": [{"types": ["APPROVAL.RESPOND.COMPLETED"],
                               "tags": [{"key": "approvalId", "value": "bm-1"}]}],
                "after_seq": observed,
            },
        })
    };
    let mut phone = client(&daemon).await;
    let mut desktop = client(&daemon).await;
    let (a, b) = tokio::join!(
        phone.call("command.submit", respond("approved")),
        desktop.call("command.submit", respond("rejected")),
    );
    let results = [a, b];
    let ok = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok, 1, "{results:?}");
    let conflict = results.iter().find_map(|r| r.as_ref().err()).unwrap();
    let rpc = conflict.rpc().unwrap();
    assert_eq!(rpc.kind(), Some(ErrorCode::Conflict));
    assert_eq!(rpc.data.as_ref().unwrap()["receipt"]["outcome"], "conflict");
    assert_eq!(
        setup.call("daemon.status", json!({})).await.unwrap()["head"],
        "2"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn lost_reply_after_restart_returns_original_receipt() {
    let home = Home::new();
    let id = CommandId::generate();
    let params = submit_params(id, json!([task_event("t1", "wf")]));
    let first = {
        let daemon = home.start().await;
        let mut c = client(&daemon).await;
        let receipt = c.call("command.submit", params.clone()).await.unwrap();
        daemon.shutdown().await;
        receipt
    };
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let retried = c.call("command.submit", params).await.unwrap();
    assert_eq!(retried["replayed"], true);
    assert_eq!(retried["receipt"], first["receipt"]);
    assert_eq!(
        c.call("daemon.status", json!({})).await.unwrap()["head"],
        "1"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn activity_projection_pages_updates_and_replays_over_socket() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let tags = json!([
        {"key": "projectId", "value": "p1"},
        {"key": "workflowId", "value": "r1"}
    ]);
    c.call(
        "command.submit",
        submit_params(
            CommandId::generate(),
            json!([
                {
                    "type": "WORKFLOW.RUN.STARTED",
                    "payload": {"project_id": "p1", "workflow_id": "r1", "status": "running"},
                    "tags": tags.clone(),
                },
                {
                    "type": "DECISION.AUDIT.MADE",
                    "payload": {
                        "auditId": "a1", "projectId": "p1", "runId": "r1",
                        "decisionKind": "plan_acceptance", "actionId": "document-type:plan", "actionLabel": "Accept plan",
                        "level": 80, "dial": 85, "outcome": "proceed", "choice": "accept",
                        "decider": "rules", "reasonCode": "within_dial", "count": 1
                    },
                    "tags": tags,
                }
            ]),
        ),
    )
    .await
    .unwrap();

    let page = c
        .call(
            "activity.list",
            json!({"project_id": "p1", "kind": "decisions", "limit": 10}),
        )
        .await
        .unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["title"], "Tamma decided: Accept plan");
    assert_eq!(page["items"][0]["decision"]["automation_level"], 85);
    let replay = c
        .call(
            "activity.replay",
            json!({"project_id": "p1", "run_id": "r1"}),
        )
        .await
        .unwrap();
    assert_eq!(replay["steps"].as_array().unwrap().len(), 2);
    let state = c
        .call(
            "activity.replay_state",
            json!({"project_id": "p1", "run_id": "r1", "seq": "1"}),
        )
        .await
        .unwrap();
    assert_eq!(state["run"]["status"], "Running");

    const MARKER: &str = "sk_test_FAKE_ACTIVITY_SOCKET_MARKER";
    c.call(
        "command.submit",
        submit_params(
            CommandId::generate(),
            json!([{
                "type": "ORC.MESSAGE.APPENDED",
                "payload": {"projectId": "p1", "text": MARKER, "secret_value": MARKER},
                "tags": [{"key": "projectId", "value": "p1"}],
            }]),
        ),
    )
    .await
    .unwrap();
    let updates = c
        .call(
            "activity.updates",
            json!({"project_id": "p1", "after_seq": page["head"].clone()}),
        )
        .await
        .unwrap();
    assert_eq!(updates["items"][0]["title"], "Tamma replied");
    assert!(!updates.to_string().contains(MARKER));
    daemon.shutdown().await;
}

#[tokio::test]
async fn events_replay_pages_at_most_128() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let events: Vec<Value> = (0..200)
        .map(|i| task_event(&format!("t{i}"), "wf"))
        .collect();
    c.call(
        "command.submit",
        submit_params(CommandId::generate(), json!(events)),
    )
    .await
    .unwrap();
    let page = c
        .call("events.replay", json!({"after_seq": "0", "limit": 500}))
        .await
        .unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 128);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["next_after_seq"], "128");
    let rest = c
        .call("events.replay", json!({"after_seq": page["next_after_seq"], "tags": [{"key": "workflowId", "value": "wf"}]}))
        .await
        .unwrap();
    assert_eq!(rest["events"].as_array().unwrap().len(), 72);
    assert_eq!(rest["has_more"], false);
    daemon.shutdown().await;
}

fn seqs(events: &Value) -> Vec<u64> {
    events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_str().unwrap().parse().unwrap())
        .collect()
}

#[tokio::test]
async fn subscription_delivers_each_delta_once_and_snapshots_large_gaps() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut writer = client(&daemon).await;
    let mut cli = client(&daemon).await;
    let mut desktop = client(&daemon).await;

    writer
        .call(
            "command.submit",
            submit_params(CommandId::generate(), json!([task_event("t0", "wf")])),
        )
        .await
        .unwrap();

    let filter = json!({"after_seq": "0", "tags": [{"key": "workflowId", "value": "wf"}]});
    let sub = cli.call("events.subscribe", filter.clone()).await.unwrap();
    assert_eq!(sub["sync"]["mode"], "delta");
    assert_eq!(seqs(&sub["sync"]["events"]), vec![1]);
    let sub_id = sub["subscription_id"].clone();
    let sub2 = desktop.call("events.subscribe", filter).await.unwrap();
    assert_eq!(sub2["sync"]["high_water"], "1");

    // Non-matching events advance the high-water mark but deliver nothing matching.
    writer
        .call(
            "command.submit",
            submit_params(CommandId::generate(), json!([task_event("x", "other")])),
        )
        .await
        .unwrap();
    // 128 matching events in one commit arrive as one delta.
    let batch: Vec<Value> = (0..128)
        .map(|i| task_event(&format!("a{i}"), "wf"))
        .collect();
    writer
        .call(
            "command.submit",
            submit_params(CommandId::generate(), json!(batch)),
        )
        .await
        .unwrap();

    let mut delivered = Vec::new();
    while delivered.len() < 128 {
        let n = cli.next_notification(WAIT).await.unwrap();
        assert_eq!(n.params["subscription_id"], sub_id);
        if n.method == "events.delta" {
            delivered.extend(seqs(&n.params["events"]));
        } else {
            panic!("unexpected {}", n.method);
        }
    }
    assert_eq!(delivered.len(), 128);
    assert!(
        delivered.windows(2).all(|w| w[0] < w[1]),
        "ordered, at most once"
    );
    assert_eq!(delivered[0], 3, "seq 2 (other workflow) is filtered out");

    // 129 matching events in one commit exceed the window: snapshot instead of deltas.
    let batch: Vec<Value> = (0..129)
        .map(|i| task_event(&format!("b{i}"), "wf"))
        .collect();
    writer
        .call(
            "command.submit",
            submit_params(CommandId::generate(), json!(batch)),
        )
        .await
        .unwrap();
    let n = cli.next_notification(WAIT).await.unwrap();
    assert_eq!(n.method, "events.snapshot");
    assert_eq!(n.params["reason"], "gap_exceeds_window");
    assert_eq!(n.params["high_water"], "259");

    // The independent desktop client observes the same persisted state.
    let mut desktop_hw = String::new();
    while desktop_hw != "259" {
        let n = desktop.next_notification(WAIT).await.unwrap();
        desktop_hw = n.params["high_water"].as_str().unwrap().to_owned();
    }

    // Resubscribing with an old cursor across a large gap yields an initial snapshot; a
    // cursor minted by another store is never trusted.
    let resub = cli
        .call(
            "events.subscribe",
            json!({"after_seq": "1", "tags": [{"key": "workflowId", "value": "wf"}]}),
        )
        .await
        .unwrap();
    assert_eq!(resub["sync"]["mode"], "snapshot");
    let foreign = cli
        .call(
            "events.subscribe",
            json!({"after_seq": "259", "store_id": "someone-else"}),
        )
        .await
        .unwrap();
    assert_eq!(foreign["sync"]["mode"], "snapshot");
    assert_eq!(foreign["sync"]["reason"], "cursor_ahead");

    let removed = cli
        .call("events.unsubscribe", json!({"subscription_id": sub_id}))
        .await
        .unwrap();
    assert_eq!(removed["removed"], true);
    daemon.shutdown().await;
}

#[tokio::test]
async fn single_instance_through_aliases() {
    let home = Home::new();
    let daemon = home.start().await;
    match tammad::start(home.config()).await {
        Err(StartError::AlreadyRunning { holder: Some(info) }) => {
            assert_eq!(info.pid, std::process::id());
            assert_eq!(info.endpoint, daemon.info.endpoint);
        }
        other => panic!("expected AlreadyRunning, got {other:?}"),
    }
    let alias = home.dir.path().parent().unwrap().join(format!(
        "{}-alias",
        home.dir.path().file_name().unwrap().to_string_lossy()
    ));
    std::os::unix::fs::symlink(home.dir.path(), &alias).unwrap();
    let aliased = StateRoot::open(&alias).unwrap();
    assert!(matches!(
        tammad::start(tammad::DaemonConfig::new(aliased)).await,
        Err(StartError::AlreadyRunning { .. })
    ));
    std::fs::remove_file(&alias).unwrap();
    daemon.shutdown().await;
}

#[tokio::test]
async fn rpc_shutdown_drains_and_releases_everything() {
    let home = Home::new();
    let daemon = home.start().await;
    let endpoint = daemon.endpoint().to_owned();
    let mut c = client(&daemon).await;
    c.call(
        "command.submit",
        submit_params(CommandId::generate(), json!([task_event("t", "w")])),
    )
    .await
    .unwrap();
    assert_eq!(
        c.call("daemon.shutdown", json!({})).await.unwrap()["draining"],
        true
    );
    tokio::time::timeout(WAIT, daemon.wait()).await.unwrap();
    assert!(!endpoint.exists(), "endpoint unlinked");
    assert!(!home.root.pid_path().exists(), "pid file removed");
    // Lock released and state durable.
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    assert_eq!(
        c.call("daemon.status", json!({})).await.unwrap()["head"],
        "1"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn stale_socket_files_are_replaced_but_other_files_are_not() {
    let home = Home::new();
    // A leftover socket from a crashed owner.
    let stale = std::os::unix::net::UnixListener::bind(home.root.socket_path()).unwrap();
    drop(stale);
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    assert!(c.call("daemon.ping", json!({})).await.is_ok());
    daemon.shutdown().await;

    std::fs::write(home.root.socket_path(), b"not a socket").unwrap();
    assert!(matches!(
        tammad::start(home.config()).await,
        Err(StartError::Bind(_))
    ));
    assert!(
        home.root.socket_path().is_file(),
        "never deletes unexpected files"
    );
}

/// #360: upgraded installations may have legacy `ORC.TOOL.APPROVAL_REQUIRED` rows in the store
/// containing an embedded `proposal` with folder paths and commands. Both `events.replay` and
/// `events.subscribe` (initial sync and live delta) must strip `proposal` while preserving event
/// ids, sequence numbers, and closed codes.
#[tokio::test]
async fn legacy_proposal_events_are_stripped_in_replay_and_subscription_sync() {
    let home = Home::new();
    let daemon = home.start().await;

    // Plain local peer without DesktopCapability.
    let mut reader = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();

    // Seed a legacy stored `ORC.TOOL.APPROVAL_REQUIRED` row containing a full `proposal` body.
    let legacy_event = |proposal_id: &str| {
        json!({
            "type": "ORC.TOOL.APPROVAL_REQUIRED",
            "payload": {
                "orcId": "orc-shop",
                "projectId": "shop",
                "tool": "workflow.start",
                "messageId": "msg-1",
                "actionKey": "platform-task:workflow.control",
                "proposalId": proposal_id,
                "flowKind": "adl.issue-to-pr",
                "proposal": {
                    "repo_path": "/home/dev/legacy-secret-360",
                    "test_command": ["cargo", "test", "--legacy-test-360"],
                    "lint_command": ["cargo", "clippy", "--legacy-lint-360"],
                    "title": "Legacy title",
                    "brief": "Legacy brief",
                }
            },
            "tags": [{"key": "projectId", "value": "shop"}]
        })
    };

    let first = reader
        .call(
            "command.submit",
            submit_params(
                CommandId::generate(),
                json!([legacy_event("prop-legacy-1")]),
            ),
        )
        .await
        .unwrap();
    let first_seq = first["receipt"]["first_seq"].as_str().unwrap().to_owned();
    let first_id = first["receipt"]["event_ids"][0]
        .as_str()
        .unwrap()
        .to_owned();

    // 1) `events.replay` strips `proposal` while preserving seq, event_id, proposalId, flowKind.
    let page = reader
        .call("events.replay", json!({"after_seq": "0", "limit": 50}))
        .await
        .unwrap();
    let ev = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event_id"] == first_id)
        .expect("replayed legacy event present");
    assert_eq!(ev["seq"], first_seq);
    assert_eq!(ev["payload"]["proposalId"], "prop-legacy-1");
    assert_eq!(ev["payload"]["flowKind"], "adl.issue-to-pr");
    assert!(ev["payload"].get("proposal").is_none(), "{ev}");
    let raw = ev.to_string();
    for secret in [
        "legacy-secret-360",
        "--legacy-test-360",
        "--legacy-lint-360",
    ] {
        assert!(!raw.contains(secret), "replay leaked `{secret}`: {raw}");
    }

    // 2) `events.subscribe` initial sync (`mode: "delta"`) strips `proposal`.
    let sub = reader
        .call("events.subscribe", json!({"after_seq": "0"}))
        .await
        .unwrap();
    assert_eq!(sub["sync"]["mode"], "delta");
    let sub_ev = sub["sync"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event_id"] == first_id)
        .expect("initial sync legacy event present");
    assert_eq!(sub_ev["seq"], first_seq);
    assert_eq!(sub_ev["payload"]["proposalId"], "prop-legacy-1");
    assert!(sub_ev["payload"].get("proposal").is_none(), "{sub_ev}");
    let sub_raw = sub_ev.to_string();
    for secret in [
        "legacy-secret-360",
        "--legacy-test-360",
        "--legacy-lint-360",
    ] {
        assert!(
            !sub_raw.contains(secret),
            "initial sync leaked `{secret}`: {sub_raw}"
        );
    }

    // 3) Live `events.delta` notification strips `proposal`.
    let second = reader
        .call(
            "command.submit",
            submit_params(
                CommandId::generate(),
                json!([legacy_event("prop-legacy-2")]),
            ),
        )
        .await
        .unwrap();
    let second_seq = second["receipt"]["first_seq"].as_str().unwrap().to_owned();
    let second_id = second["receipt"]["event_ids"][0]
        .as_str()
        .unwrap()
        .to_owned();

    let delta = reader.next_notification(WAIT).await.unwrap();
    assert_eq!(delta.method, "events.delta");
    let delta_ev = delta.params["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event_id"] == second_id)
        .expect("live delta legacy event present");
    assert_eq!(delta_ev["seq"], second_seq);
    assert_eq!(delta_ev["payload"]["proposalId"], "prop-legacy-2");
    assert!(delta_ev["payload"].get("proposal").is_none(), "{delta_ev}");
    let delta_raw = delta_ev.to_string();
    for secret in [
        "legacy-secret-360",
        "--legacy-test-360",
        "--legacy-lint-360",
    ] {
        assert!(
            !delta_raw.contains(secret),
            "live delta leaked `{secret}`: {delta_raw}"
        );
    }

    daemon.shutdown().await;
}

#[path = "ipc/request_ids.rs"]
mod request_ids;
