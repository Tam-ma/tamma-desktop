//! End-to-end daemon JSON-RPC tests for the project peer channel:
//! 1. Same-computer `orc.peer.send` -> governance asks -> Desktop session `task.respond` approves
//!    (non-Desktop client refused!) -> `orc.peer.reply` -> `orc.peer.status` + metadata-only DCB events.
//! 2. Real two-daemon cross-computer delivery over LAN WebSocket (`op = 6`) with authentic
//!    `Purpose::DesktopPeer` AEAD envelope + verified peer receipt (and email-only session refusal).
//! 3. Real no-ack / bad-receipt WebSocket tests proving `SaqrPeerTransport` never fabricates
//!    `acked_at` and keeps unacknowledged messages `queued_offline`.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{client, Home, WAIT};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tamma_core::EventFilter;
use tamma_saqr::backup::KdfParams;
use tamma_saqr::client::PairingClient;
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::qr::PairingQr;
use tamma_saqr::util::{b64url, now_ms};
use tammad::{Client, RunningDaemon, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

async fn start_fast(home: &Home) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.schedule_tick = None;
    cfg.saqr.backup_params = KdfParams::MIN;
    tammad::start(cfg).await.unwrap()
}

/// Registers a real local Git project via `project.add` and returns its `project_id`.
async fn register_project(desktop: &mut Client, parent: &std::path::Path, name: &str) -> String {
    let dir = parent.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let status = Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success(), "git init failed for {}", dir.display());
    let added = desktop
        .call("project.add", json!({"path": dir.to_str().unwrap()}))
        .await
        .unwrap();
    added["project_id"].as_str().unwrap().to_owned()
}

/// Builds a synthetic compact JWT carrying `claims` (display/subject extraction only; no secrets).
fn fake_jwt(claims: Value) -> String {
    let h = b64url(br#"{"alg":"EdDSA","typ":"JWT"}"#);
    let p = b64url(claims.to_string().as_bytes());
    format!("{h}.{p}.sig")
}

async fn sign_in_subject(desktop: &mut Client, sub: &str) {
    desktop
        .call(
            "brain.auth.set_session",
            json!({"seat_jwt": fake_jwt(json!({"sub": sub, "email": format!("{sub}@example.test")}))}),
        )
        .await
        .unwrap();
}

async fn enable_lan(client: &mut Client) -> String {
    client
        .call(
            "remote.config.set",
            json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0}}),
        )
        .await
        .unwrap();
    tokio::time::timeout(WAIT, async {
        loop {
            let st = client.call("remote.status", json!({})).await.unwrap();
            if let Some(addr) = st["routes"]
                .as_array()
                .and_then(|arr| arr.iter().find(|r| r["kind"] == "lan"))
                .and_then(|r| r["address"].as_str())
                .filter(|a| a.starts_with("ws://127.0.0.1:"))
            {
                break addr.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("LAN gateway did not publish a route")
}

async fn ws_gateway_op(url: &str, op: u8, payload: &[u8]) -> Result<Vec<u8>, String> {
    let (mut ws, _) = tokio::time::timeout(WAIT, tokio_tungstenite::connect_async(url))
        .await
        .unwrap()
        .unwrap();
    let mut pkt = Vec::with_capacity(1 + payload.len());
    pkt.push(op);
    pkt.extend_from_slice(payload);
    ws.send(Message::binary(pkt)).await.unwrap();
    let reply = tokio::time::timeout(WAIT, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data();
    let _ = ws.close(None).await;
    if reply.first() == Some(&op) {
        Ok(reply[1..].to_vec())
    } else {
        Err(String::from_utf8_lossy(&reply[1..]).into_owned())
    }
}

async fn pair_desktop_peer(
    host_client: &mut Client,
    peer_keys: &DeviceKeys,
    label: &str,
    remote_host_id: &str,
    peer_identity: &str,
    peer_route: Option<&str>,
) {
    let lan_url = enable_lan(host_client).await;
    let start = host_client
        .call("device.pair.start", json!({}))
        .await
        .unwrap();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), now_ms()).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let pairing = PairingClient::new(peer_keys, qr, &bundle, label, "macos")
        .unwrap()
        .with_desktop_peer(remote_host_id, tamma_saqr::account_subject(peer_identity));
    let expected_sas = pairing.sas();
    let (m1, _init) = pairing.request(now_ms()).unwrap();
    ws_gateway_op(&lan_url, 2, &m1).await.unwrap();
    let pending = host_client
        .call("device.pair.pending", json!({}))
        .await
        .unwrap();
    let req = pending["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["sas"] == expected_sas)
        .expect("pending pairing request must exist");
    let mut approve = json!({
        "requestId": req["requestId"],
        "sas": expected_sas,
    });
    if let Some(route) = peer_route {
        approve["peerRoute"] = json!(route);
    }
    let approved = host_client
        .call("device.pair.approve", approve)
        .await
        .unwrap();
    assert_eq!(approved["status"], "active");
}

#[tokio::test]
async fn peer_send_asks_for_desktop_approval_and_completes_round_trip_with_metadata_only_events() {
    let home = Home::new();
    let daemon = start_fast(&home).await;
    let mut desktop = client(&daemon).await;
    let mut non_desktop = Client::connect_and_hello(daemon.endpoint(), "plain-client")
        .await
        .unwrap();

    let repos = tempfile::tempdir().unwrap();
    let proj_alpha = register_project(&mut desktop, repos.path(), "alpha").await;
    let proj_beta = register_project(&mut desktop, repos.path(), "beta").await;

    // Sending to a non-existent project on the same computer returns NotFound.
    let missing_err = desktop
        .call(
            "orc.peer.send",
            json!({
                "message_id": "daemon-pm-missing",
                "from_project_id": proj_alpha,
                "to_project_id": "proj-nonexistent",
                "text": "Should fail with not found",
            }),
        )
        .await
        .unwrap_err();
    assert!(
        missing_err.to_string().contains("does not exist"),
        "expected not-found for unknown target project: {missing_err}"
    );

    // At default dial (75), `agent-action:peer.message` asks the user.
    let pending = desktop
        .call(
            "orc.peer.send",
            json!({
                "message_id": "daemon-pm-1",
                "from_project_id": proj_alpha,
                "to_project_id": proj_beta,
                "text": "Can proj-beta bump the shared schema? CANARY_BODY_SECRET",
                "metadata": {"topic": "schema"},
            }),
        )
        .await
        .unwrap();
    assert_eq!(pending["state"], "needs_you", "{pending}");
    let task_id = pending["task_id"].as_str().unwrap().to_owned();

    let inbox = desktop.call("task.inbox", json!({})).await.unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == task_id)
        .unwrap();

    // Non-Desktop IPC session (no user-session capability) MUST NOT approve peer sends.
    let unauthorized = non_desktop
        .call(
            "task.respond",
            json!({
                "task_id": task_id,
                "expected_revision": task["revision"],
                "response": "accept",
                "command_id": uuid::Uuid::now_v7().to_string(),
            }),
        )
        .await
        .unwrap_err();
    assert!(
        unauthorized.rpc().is_some(),
        "non-desktop client must be refused: {unauthorized}"
    );

    // Approve via Desktop capability session (`task.respond`).
    let approved = desktop
        .call(
            "task.respond",
            json!({
                "task_id": task_id,
                "expected_revision": task["revision"],
                "response": "accept",
                "command_id": uuid::Uuid::now_v7().to_string(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(approved["peer"]["state"], "acked", "{approved}");

    // Target project replies, sender sees the reply via `orc.peer.status`.
    let replied = desktop
        .call(
            "orc.peer.reply",
            json!({
                "project_id": proj_beta,
                "message_id": "daemon-pm-1",
                "text": "Schema v2 is ready.",
                "metadata": {"version": 2},
            }),
        )
        .await
        .unwrap();
    assert_eq!(replied["state"], "replied", "{replied}");

    let status = desktop
        .call(
            "orc.peer.status",
            json!({
                "project_id": proj_alpha,
                "message_id": "daemon-pm-1",
            }),
        )
        .await
        .unwrap();
    assert_eq!(status["state"], "replied", "{status}");
    assert_eq!(status["reply"], "Schema v2 is ready.");

    let wake = desktop
        .call(
            "orc.peer.wake",
            json!({
                "project_id": proj_beta, "message_id": "daemon-pm-1"
            }),
        )
        .await
        .unwrap();
    let cached = &wake["replies"][0];
    assert_eq!(cached["replayed"], true);
    assert_eq!(cached["reply"], status["reply"]);

    // Verify metadata-only events in the DCB event store contain no message body text.
    let replayed = desktop
        .call(
            "events.replay",
            json!({"after_seq": 0, "filter": EventFilter::default(), "limit": 200}),
        )
        .await
        .unwrap();
    let serialized = replayed.to_string();
    assert!(
        !serialized.contains("CANARY_BODY_SECRET"),
        "DCB events must never contain peer message body text"
    );
    let types: Vec<&str> = replayed["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["type"].as_str())
        .collect();
    assert!(types.contains(&"ORC.PEER.SENT"), "{types:?}");
    assert!(types.contains(&"ORC.PEER.RECEIVED"), "{types:?}");
    assert!(types.contains(&"ORC.PEER.REPLIED"), "{types:?}");

    daemon.shutdown().await;
}

#[tokio::test]
async fn remote_peer_delivers_real_sealed_frame_over_ws_and_verifies_receipt() {
    let home_a = Home::new();
    let home_b = Home::new();
    let daemon_a = start_fast(&home_a).await;
    let daemon_b = start_fast(&home_b).await;
    let mut client_a = client(&daemon_a).await;
    let mut client_b = client(&daemon_b).await;

    // Enable Daemon B's real LAN WebSocket gateway on an ephemeral loopback port.
    let route_b = enable_lan(&mut client_b).await;

    // 1. Email-only session JWT (no `sub`/`user_id`) must fail closed on remote pairing over WS.
    client_b
        .call(
            "brain.auth.set_session",
            json!({"seat_jwt": fake_jwt(json!({"email": "alice@example.test"}))}),
        )
        .await
        .unwrap();
    let temp_keys = DeviceKeys::generate();
    let start_b = client_b.call("device.pair.start", json!({})).await.unwrap();
    let qr_b = PairingQr::parse(start_b["uri"].as_str().unwrap(), now_ms()).unwrap();
    let bundle_b: HostKeyBundle = serde_json::from_value(start_b["bundle"].clone()).unwrap();
    let email_only_req = PairingClient::new(&temp_keys, qr_b, &bundle_b, "Laptop", "macos")
        .unwrap()
        .with_desktop_peer(
            "host-a-temp",
            tamma_saqr::account_subject("alice@example.test"),
        )
        .request(now_ms())
        .unwrap()
        .0;
    let email_only_err = ws_gateway_op(&route_b, 2, &email_only_req)
        .await
        .unwrap_err();
    assert_eq!(
        email_only_err,
        tamma_saqr::codes::SIGN_IN_REQUIRED,
        "email-only JWT must fail closed: {email_only_err}"
    );

    // 2. Both daemons sign in as the same stable account subject (`sub`).
    sign_in_subject(&mut client_a, "usr_alice_001").await;
    sign_in_subject(&mut client_b, "usr_alice_001").await;

    // Register real projects on both daemons.
    let repos = tempfile::tempdir().unwrap();
    let proj_a = register_project(&mut client_a, repos.path(), "app-a").await;
    let proj_b = register_project(&mut client_b, repos.path(), "service-b").await;

    // 3. Real end-to-end N3 desktop-to-desktop pairing:
    //    Daemon B creates a pairing link -> Daemon A calls `device.peer.connect` ->
    //    both screens show the EXACT same 4-char SAS -> Daemon A confirms SAS ->
    //    Daemon B approves with SAS -> Daemon A calls `device.peer.complete` with SAS!
    let start_b = client_b.call("device.pair.start", json!({})).await.unwrap();
    let pair_uri = start_b["uri"].as_str().unwrap().to_owned();
    // A closed gateway and an unreadable identity both leave this invitation usable.
    for (replies, expected) in [
        (vec![None], tamma_saqr::codes::ROUTE_UNAVAILABLE),
        (vec![Some(vec![1, b'{'])], tamma_saqr::codes::BUNDLE_INVALID),
        (
            vec![
                Some([vec![1], serde_json::to_vec(&start_b["bundle"]).unwrap()].concat()),
                None,
            ],
            tamma_saqr::codes::ROUTE_UNAVAILABLE,
        ),
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("ws://{}/saqr", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (n, reply) in replies.into_iter().enumerate() {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = accept_async(tcp).await.unwrap();
                let request = ws.next().await.unwrap().unwrap().into_data();
                assert_eq!(usize::from(request[0]), n + 1);
                if let Some(frame) = reply {
                    ws.send(Message::binary(frame)).await.unwrap();
                }
            }
        });
        let err = client_a
            .call("device.peer.connect", json!({"uri":pair_uri, "route":url}))
            .await
            .unwrap_err();
        assert_eq!(err.rpc().unwrap().data.as_ref().unwrap()["code"], expected);
        tokio::time::timeout(WAIT, server).await.unwrap().unwrap();
    }
    let challenge = client_a
        .call("device.peer.connect", json!({"uri": pair_uri}))
        .await
        .unwrap();
    let pairing_id = challenge["pairingId"].as_str().unwrap().to_owned();
    let sas_a = challenge["sas"].as_str().unwrap().to_owned();
    assert_eq!(sas_a.len(), 4);

    let second = client_b.call("device.pair.start", json!({})).await.unwrap();
    let other_challenge = client_a
        .call("device.peer.connect", json!({"uri":second["uri"]}))
        .await
        .unwrap();
    assert_ne!(other_challenge["pairingId"], pairing_id);
    // A second handshake leaves the first one available for its person's confirmation.
    // Initiating side MUST explicitly confirm the matching SAS before completing.
    for bad_params in [
        json!({"pairingId": pairing_id, "label": "Alice Mac Studio"}),
        json!({"pairingId": pairing_id, "sas": "ZZZZ", "label": "Alice Mac Studio"}),
    ] {
        let bad_err = client_a
            .call("device.peer.complete", bad_params)
            .await
            .unwrap_err();
        assert_eq!(
            bad_err
                .rpc()
                .and_then(|r| r.data.as_ref())
                .and_then(|d| d["code"].as_str()),
            Some(tamma_saqr::codes::SAS_MISMATCH)
        );
    }

    // Calling `device.peer.complete` with confirmed SAS before Daemon B approves returns PAIRING.PENDING.
    let pending_err = client_a
        .call(
            "device.peer.complete",
            json!({"pairingId": pairing_id, "sas": sas_a, "label": "Alice Mac Studio"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        pending_err
            .rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str()),
        Some(tamma_saqr::codes::PAIRING_PENDING)
    );

    // Daemon B sees the pending computer request with the EXACT same 4-char SAS and approves it.
    let pending_b = client_b
        .call("device.pair.pending", json!({}))
        .await
        .unwrap();
    let req_b = pending_b["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["sas"] == sas_a)
        .expect("Daemon B must show pending pairing with matching SAS");
    assert_eq!(req_b["deviceKind"], "desktop");
    client_b
        .call(
            "device.pair.approve",
            json!({"requestId": req_b["requestId"], "sas": sas_a}),
        )
        .await
        .unwrap();

    // Daemon A finishes connecting: Noise IK session opens, envelope secret + route are stored.
    let completed = client_a
        .call(
            "device.peer.complete",
            json!({"pairingId": pairing_id, "sas": sas_a, "label": "Alice Mac Studio"}),
        )
        .await
        .unwrap();
    assert_eq!(completed["status"], "active");
    assert_eq!(completed["deviceKind"], "desktop");
    let paired_device_id = completed["deviceId"].as_str().unwrap().to_owned();

    // 5. Send a cross-computer peer message from Daemon A -> Daemon B.
    let pending = client_a
        .call(
            "orc.peer.send",
            json!({
                "message_id": "two-daemon-pm-1",
                "from_project_id": proj_a,
                "to_project_id": proj_b,
                "to_device_id": paired_device_id,
                "text": "Please run the release verification on Mac Studio.",
                "metadata": {"release": "v1.0.0"},
            }),
        )
        .await
        .unwrap();
    assert_eq!(pending["state"], "needs_you", "{pending}");
    let inbox = client_a.call("task.inbox", json!({})).await.unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == pending["task_id"])
        .unwrap();

    // Approving transmits the real AEAD-sealed Purpose::DesktopPeer frame over TCP WebSocket to
    // Daemon B's LAN gateway, receives Daemon B's AEAD-sealed receipt, and authenticates it!
    let approved = client_a
        .call(
            "task.respond",
            json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "response": "accept",
                "command_id": uuid::Uuid::now_v7().to_string(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(approved["peer"]["state"], "acked", "{approved}");
    assert_eq!(approved["peer"]["acked"], true);
    let acked_at = approved["peer"]["acked_at"].as_str().unwrap().to_owned();

    // 6. Verify Daemon B actually decrypted, verified, and persisted the inbound peer message!
    let msgs_b = client_b
        .call("orc.peer.messages", json!({"project_id": proj_b}))
        .await
        .unwrap();
    let arr = msgs_b["messages"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "{msgs_b}");
    assert_eq!(arr[0]["direction"], "inbound");
    assert_eq!(arr[0]["message_id"], "two-daemon-pm-1");
    assert_eq!(
        arr[0]["text"],
        "Please run the release verification on Mac Studio."
    );
    assert_eq!(
        arr[0]["acked_at"].as_str().unwrap(),
        acked_at,
        "sender acked_at must come from the remote peer's verified receipt"
    );

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_ipc_blocks_envelope_ingest_and_gates_peer_methods_to_desktop_and_refuses_agent() {
    let home = Home::new();
    let daemon = start_fast(&home).await;
    let mut desktop = client(&daemon).await;
    let mut plain = Client::connect_and_hello(daemon.endpoint(), "plain-client")
        .await
        .unwrap();

    // 1. Plain same-UID client MUST be refused with GOVERNANCE.USER_SESSION_REQUIRED on all
    //    pairing/peer methods and remote transport wire methods.
    for (method, params) in [
        ("device.pair.start", json!({})),
        ("device.peer.configure", json!({"deviceId": "dev-1"})),
        ("device.peer.connect", json!({"uri": "tamma://pair?v=1"})),
        (
            "device.peer.complete",
            json!({"pairingId": "pair-1", "sas": "7K2M"}),
        ),
        ("remote.pair.handshake", json!({"message": "AAAA"})),
        ("remote.session.open", json!({"message": "AAAA"})),
        ("remote.envelope.ingest", json!({"frame": "AAAA"})),
    ] {
        let err = plain.call(method, params).await.unwrap_err();
        let code = err
            .rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str());
        assert_eq!(
            code,
            Some(CODE_USER_SESSION_REQUIRED),
            "plain client calling {method} must be refused with {CODE_USER_SESSION_REQUIRED}: {err}"
        );
    }

    // 2. Even a verified Desktop session MUST NEVER reach remote transport wire methods over local IPC.
    for (method, params) in [
        ("remote.pair.handshake", json!({"message": "AAAA"})),
        ("remote.session.open", json!({"message": "AAAA"})),
        ("remote.envelope.ingest", json!({"frame": "AAAA"})),
    ] {
        let desktop_err = desktop.call(method, params).await.unwrap_err();
        assert_eq!(
            desktop_err
                .rpc()
                .and_then(|r| r.data.as_ref())
                .and_then(|d| d["code"].as_str()),
            Some(tamma_saqr::codes::METHOD_FORBIDDEN),
            "{method} must be blocked on local IPC even for Desktop: {desktop_err}"
        );
    }

    // 3. A provider/agent subprocess attempting `device.peer.configure`, `device.peer.connect`,
    //    `device.peer.complete`, or `remote.envelope.ingest` over local IPC MUST be refused with
    //    GOVERNANCE.AGENT_FORBIDDEN.
    let work = tempfile::tempdir().unwrap();
    let report_path = work.path().join("agent-report.json");
    let script_path = work.path().join("agent-probe.py");
    let sock_path = daemon.endpoint().to_str().unwrap().to_owned();
    let script = format!(
        r#"#!/usr/bin/env python3
import json, socket, struct, sys

if "--version" in sys.argv:
    print("2.1.0")
    sys.exit(0)

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {{"version": "99.0.0"}} if version else {{"effective": settings, "sources": []}}
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
    return sys.stdin.readline()

_prompt = first_prompt()
print(json.dumps({{"type": "system", "subtype": "init", "session_id": "probe"}}), flush=True)

sock_path = {sock_path:?}
report_path = {report_path:?}

def send_frame(s, obj):
    payload = json.dumps(obj).encode("utf-8")
    body = b"\x01" + payload
    s.sendall(struct.pack(">I", len(body)) + body)

def recv_frame(s):
    hdr = b""
    while len(hdr) < 4:
        chunk = s.recv(4 - len(hdr))
        if not chunk:
            raise EOFError()
        hdr += chunk
    length = struct.unpack(">I", hdr)[0]
    body = b""
    while len(body) < length:
        chunk = s.recv(length - len(body))
        if not chunk:
            raise EOFError()
        body += chunk
    return json.loads(body[1:].decode("utf-8"))

def rpc(method, params):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock_path)
    hello = {{
        "protocol": {{"major": 1, "minor": 0}},
        "client": {{"name": "agent-probe", "version": "0.1.0"}},
        "encodings": ["json"], "features": [],
    }}
    send_frame(s, {{"jsonrpc":"2.0","id":1,"method":"daemon.hello","params":hello}})
    _ack = recv_frame(s)
    send_frame(s, {{"jsonrpc":"2.0","id":2,"method":method,"params":params}})
    res = recv_frame(s)
    s.close()
    return res

results = {{
    "pair_start": rpc("device.pair.start", {{}}),
    "configure": rpc("device.peer.configure", {{"deviceId": "dev-1"}}),
    "connect": rpc("device.peer.connect", {{"uri": "tamma://pair?v=1"}}),
    "complete": rpc("device.peer.complete", {{"pairingId": "pair-1", "sas": "7K2M"}}),
    "handshake": rpc("remote.pair.handshake", {{"message": "AAAA"}}),
    "session_open": rpc("remote.session.open", {{"message": "AAAA"}}),
    "ingest": rpc("remote.envelope.ingest", {{"frame": "AAAA"}}),
}}
with open(report_path, "w") as f:
    json.dump(results, f)

print(json.dumps({{
    "type": "result", "subtype": "success", "is_error": False,
    "session_id": "probe", "result": "done",
    "usage": {{"input_tokens": 1, "output_tokens": 1}},
    "modelUsage": {{"probe-model": {{"inputTokens": 1, "outputTokens": 1}}}}
}}), flush=True)
"#
    );
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

    desktop
        .call(
            "provider.account.register",
            json!({
                "instance_id": "probe-acct",
                "account_home": "isolated",
                "driver": "claude",
                "models": ["probe-model"],
                "config": {"binary": script_path},
            }),
        )
        .await
        .unwrap();
    desktop
        .call(
            "provider.routing.chain.set",
            json!({
                "chain": {
                    "id": "probe-chain",
                    // The Chat ranking: a chain without a role routes no work.
                    "scope": {"project": "default", "role": "orchestrator"},
                    "entries": [{"instance_id": "probe-acct", "model": "probe-model"}]
                }
            }),
        )
        .await
        .unwrap();
    desktop
        .call(
            "provider.turn.run",
            json!({"workflow_id": "wf-n1-probe", "input": "probe", "project_id": "default"}),
        )
        .await
        .unwrap();

    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    for key in [
        "pair_start",
        "configure",
        "connect",
        "complete",
        "handshake",
        "session_open",
        "ingest",
    ] {
        assert_eq!(
            report[key]["error"]["data"]["code"], CODE_AGENT_FORBIDDEN,
            "agent session calling {key} must be refused with {CODE_AGENT_FORBIDDEN}: {report}"
        );
    }

    daemon.shutdown().await;
}

#[tokio::test]
async fn remote_peer_stays_queued_offline_when_ws_peer_does_not_ack_or_forges_receipt() {
    let home_a = Home::new();
    let daemon_a = start_fast(&home_a).await;
    let mut client_a = client(&daemon_a).await;

    sign_in_subject(&mut client_a, "usr_alice_001").await;
    let repos = tempfile::tempdir().unwrap();
    let proj_a = register_project(&mut client_a, repos.path(), "app-a").await;

    // Spin up a real TCP WebSocket server:
    // - 1st connection: receives `[6, ...]` and closes immediately without sending any receipt.
    // - 2nd connection: receives `[6, ...]` and sends a forged/corrupted receipt `[6, 1, 2, 3, 4]`.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_op6 = Arc::new(AtomicUsize::new(0));
    let seen_bg = seen_op6.clone();
    let server = tokio::spawn(async move {
        for attempt in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Binary(data))) = ws.next().await {
                if data.first() == Some(&6) && data.len() > 32 {
                    seen_bg.fetch_add(1, Ordering::SeqCst);
                }
                if attempt == 1 {
                    let _ = ws
                        .send(Message::binary(vec![6, 0xde, 0xad, 0xbe, 0xef]))
                        .await;
                }
            }
            let _ = ws.close(None).await;
        }
    });

    // Deterministically exercise a leading-dash/underscore Saqr base64url device handle end-to-end.
    let peer_keys = DeviceKeys::from_seeds("-silent_studio_0123456", &[0x11; 32], &[0x22; 32]);
    pair_desktop_peer(
        &mut client_a,
        &peer_keys,
        "Silent Studio",
        "host-silent-studio",
        "usr_alice_001",
        Some(&format!("ws://{addr}/saqr")),
    )
    .await;

    // 1st attempt: peer accepts the sealed frame and closes without ack -> MUST stay queued_offline.
    let pending = client_a
        .call(
            "orc.peer.send",
            json!({
                "message_id": "no-ack-pm-1",
                "from_project_id": proj_a,
                "to_project_id": "proj-remote",
                "to_device_id": peer_keys.device_id,
                "text": "Do not fabricate acks",
                "timeout_ms": 60_000,
            }),
        )
        .await
        .unwrap();
    let inbox = client_a.call("task.inbox", json!({})).await.unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == pending["task_id"])
        .unwrap();
    let approved = client_a
        .call(
            "task.respond",
            json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "response": "accept",
                "command_id": uuid::Uuid::now_v7().to_string(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(approved["peer"]["state"], "queued_offline", "{approved}");
    assert_eq!(approved["peer"]["acked"], false);
    assert!(approved["peer"]["acked_at"].is_null());
    assert_eq!(
        approved["peer"]["waiting_message"],
        "Waiting for Silent Studio to come online"
    );

    // 2nd attempt (forced retry): peer returns forged receipt bytes -> MUST still stay queued_offline!
    let retry = client_a
        .call("orc.peer.retry_offline", json!({"force": true}))
        .await
        .unwrap();
    assert_eq!(retry["delivered"], 0, "{retry}");
    assert_eq!(retry["still_offline"], 1, "{retry}");

    let status = client_a
        .call(
            "orc.peer.status",
            json!({"project_id": proj_a, "message_id": "no-ack-pm-1"}),
        )
        .await
        .unwrap();
    assert_eq!(status["state"], "queued_offline", "{status}");
    assert_eq!(status["acked"], false);
    assert!(status["acked_at"].is_null());

    tokio::time::timeout(WAIT, server).await.unwrap().unwrap();
    assert_eq!(
        seen_op6.load(Ordering::SeqCst),
        2,
        "transport must have actually transmitted the sealed op=6 frame on both attempts"
    );

    daemon_a.shutdown().await;
}

/// Sends a peer message from `client` and approves it on the sender's Desktop.
async fn send_approved_peer_message(
    client: &mut Client,
    message_id: &str,
    from_project: &str,
    to_project: &str,
    device: &str,
) -> Value {
    let pending = client
        .call(
            "orc.peer.send",
            json!({
                "message_id": message_id,
                "from_project_id": from_project,
                "to_project_id": to_project,
                "to_device_id": device,
                "text": format!("hello from {message_id}"),
            }),
        )
        .await
        .unwrap();
    assert_eq!(pending["state"], "needs_you", "{pending}");
    let inbox = client.call("task.inbox", json!({})).await.unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == pending["task_id"])
        .unwrap()
        .clone();
    client
        .call(
            "task.respond",
            json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "response": "accept",
                "command_id": uuid::Uuid::now_v7().to_string(),
            }),
        )
        .await
        .unwrap()
}

async fn inbound_message_ids(client: &mut Client, project: &str) -> Vec<String> {
    let msgs = client
        .call("orc.peer.messages", json!({"project_id": project}))
        .await
        .unwrap();
    msgs["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["direction"] == "inbound")
        .map(|m| m["message_id"].as_str().unwrap().to_owned())
        .collect()
}

/// Issue #288: pairing two computers goes both ways, and both keep what they need to reach the
/// other after both daemons restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_computers_message_each_other_both_ways_after_both_restart() {
    let home_a = Home::new();
    let home_b = Home::new();
    let daemon_a = start_fast(&home_a).await;
    let daemon_b = start_fast(&home_b).await;
    let mut client_a = client(&daemon_a).await;
    let mut client_b = client(&daemon_b).await;
    sign_in_subject(&mut client_a, "usr_two_way_001").await;
    sign_in_subject(&mut client_b, "usr_two_way_001").await;
    let repos = tempfile::tempdir().unwrap();
    let proj_a = register_project(&mut client_a, repos.path(), "app-a").await;
    let proj_b = register_project(&mut client_b, repos.path(), "service-b").await;
    enable_lan(&mut client_b).await;

    // A joins B: link, SAS on both screens, approval on B, completion on A.
    let start_b = client_b.call("device.pair.start", json!({})).await.unwrap();
    let challenge = client_a
        .call("device.peer.connect", json!({"uri": start_b["uri"]}))
        .await
        .unwrap();
    let sas = challenge["sas"].as_str().unwrap().to_owned();
    let pending_b = client_b
        .call("device.pair.pending", json!({}))
        .await
        .unwrap();
    let req_b = pending_b["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["sas"] == sas.as_str())
        .unwrap()
        .clone();
    client_b
        .call(
            "device.pair.approve",
            json!({"requestId": req_b["requestId"], "sas": sas}),
        )
        .await
        .unwrap();
    let completed = client_a
        .call(
            "device.peer.complete",
            json!({"pairingId": challenge["pairingId"], "sas": sas}),
        )
        .await
        .unwrap();
    assert_eq!(completed["twoWay"], true, "{completed}");
    let device = completed["deviceId"].as_str().unwrap().to_owned();

    // Both computers restart.
    drop(client_a);
    drop(client_b);
    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    let daemon_a = start_fast(&home_a).await;
    let daemon_b = start_fast(&home_b).await;
    let mut client_a = client(&daemon_a).await;
    let mut client_b = client(&daemon_b).await;
    sign_in_subject(&mut client_a, "usr_two_way_001").await;
    sign_in_subject(&mut client_b, "usr_two_way_001").await;

    // Each computer lists the other under the pair's one id.
    for c in [&mut client_a, &mut client_b] {
        let list = c.call("device.list", json!({})).await.unwrap();
        assert!(
            list["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["deviceId"] == device.as_str()
                    && d["status"] == "active"
                    && d["deviceKind"] == "desktop"),
            "{list}"
        );
    }

    // The LAN ports changed with the restart: each side learns the other's new address.
    let route_a = enable_lan(&mut client_a).await;
    let route_b = enable_lan(&mut client_b).await;
    client_a
        .call(
            "device.peer.configure",
            json!({"deviceId": device, "peerRoute": route_b}),
        )
        .await
        .unwrap();
    client_b
        .call(
            "device.peer.configure",
            json!({"deviceId": device, "peerRoute": route_a}),
        )
        .await
        .unwrap();

    // A -> B.
    let sent =
        send_approved_peer_message(&mut client_a, "two-way-ab", &proj_a, &proj_b, &device).await;
    assert_eq!(sent["peer"]["state"], "acked", "{sent}");
    assert_eq!(
        inbound_message_ids(&mut client_b, &proj_b).await,
        ["two-way-ab"]
    );
    // B -> A, which the one-way pairing could not do at all.
    let sent =
        send_approved_peer_message(&mut client_b, "two-way-ba", &proj_b, &proj_a, &device).await;
    assert_eq!(sent["peer"]["state"], "acked", "{sent}");
    assert_eq!(
        inbound_message_ids(&mut client_a, &proj_a).await,
        ["two-way-ba"]
    );

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
}
