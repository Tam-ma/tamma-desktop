//! End-to-end daemon JSON-RPC tests for the project peer channel:
//! 1. Same-computer `orc.peer.send` -> governance asks -> Desktop session `task.respond` approves
//!    (non-Desktop client refused!) -> `orc.peer.reply` -> `orc.peer.status` + metadata-only DCB events.
//! 2. Real two-daemon cross-computer delivery over LAN WebSocket (`op = 6`) with authentic
//!    `Purpose::DesktopPeer` AEAD envelope + verified peer receipt (and email-only session refusal).
//! 3. Real no-ack / bad-receipt WebSocket tests proving `SaqrPeerTransport` never fabricates
//!    `acked_at` and keeps unacknowledged messages `queued_offline`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{client, Home, WAIT};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tamma_core::EventFilter;
use tamma_saqr::backup::KdfParams;
use tamma_saqr::client::{open_session, PairingClient};
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::qr::PairingQr;
use tamma_saqr::util::{b64url, b64url_decode, now_ms};
use tammad::{Client, RunningDaemon};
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

async fn pair_desktop_peer(
    host_client: &mut Client,
    peer_keys: &DeviceKeys,
    label: &str,
    remote_host_id: &str,
    peer_identity: &str,
    peer_route: Option<&str>,
) {
    let start = host_client
        .call("device.pair.start", json!({}))
        .await
        .unwrap();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), now_ms()).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let pairing = PairingClient::new(peer_keys, qr, &bundle, label, "macos")
        .unwrap()
        .with_desktop_peer(remote_host_id, tamma_saqr::account_subject(peer_identity));
    let (m1, _init) = pairing.request(now_ms()).unwrap();
    let hs = host_client
        .call("remote.pair.handshake", json!({"message": b64url(&m1)}))
        .await
        .unwrap();
    let mut approve = json!({
        "requestId": hs["requestId"],
        "sas": hs["sas"],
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
    let mut non_desktop = Client::connect(daemon.endpoint()).await.unwrap();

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

    // 1. Email-only session JWT (no `sub`/`user_id`) must fail closed on remote pairing.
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
    let email_only_err = client_b
        .call(
            "remote.pair.handshake",
            json!({"message": b64url(&email_only_req)}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        email_only_err
            .rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str()),
        Some(tamma_saqr::codes::SIGN_IN_REQUIRED),
        "email-only JWT must fail closed: {email_only_err}"
    );

    // 2. Both daemons sign in as the same stable account subject (`sub`).
    sign_in_subject(&mut client_a, "usr_alice_001").await;
    sign_in_subject(&mut client_b, "usr_alice_001").await;

    // Register real projects on both daemons.
    let repos = tempfile::tempdir().unwrap();
    let proj_a = register_project(&mut client_a, repos.path(), "app-a").await;
    let proj_b = register_project(&mut client_b, repos.path(), "service-b").await;

    // 3. Enable Daemon B's real LAN WebSocket gateway on an ephemeral loopback port.
    client_b
        .call(
            "remote.config.set",
            json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0}}),
        )
        .await
        .unwrap();
    let route_b = tokio::time::timeout(WAIT, async {
        loop {
            let st = client_b.call("remote.status", json!({})).await.unwrap();
            if let Some(addr) = st["routes"]
                .as_array()
                .and_then(|arr| arr.iter().find(|r| r["kind"] == "lan"))
                .and_then(|r| r["address"].as_str())
            {
                break addr.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Daemon B LAN gateway did not publish a route");

    let host_a_id = client_a.call("remote.status", json!({})).await.unwrap()["hostId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bundle_b: HostKeyBundle =
        serde_json::from_value(client_b.call("saqr.host.bundle", json!({})).await.unwrap())
            .unwrap();
    let host_b_id = bundle_b.host_id.clone();

    // 4. Pair Daemon A's device key onto Daemon B, open a real Noise IK session to get B's real
    //    per-epoch envelope secret, and configure the matching desktop peer entry on Daemon A.
    let shared_peer_keys = DeviceKeys::generate();
    pair_desktop_peer(
        &mut client_b,
        &shared_peer_keys,
        "Alice MacBook",
        &host_a_id,
        "usr_alice_001",
        None,
    )
    .await;

    let noise_b: [u8; 32] = b64url_decode(&bundle_b.noise_key)
        .unwrap()
        .try_into()
        .unwrap();
    let (sess_m1, pending_sess) =
        open_session(&shared_peer_keys, &host_b_id, noise_b, now_ms(), None).unwrap();
    let sess_resp = client_b
        .call("remote.session.open", json!({"message": b64url(&sess_m1)}))
        .await
        .unwrap();
    let sess = pending_sess
        .finish(&b64url_decode(sess_resp["message"].as_str().unwrap()).unwrap())
        .unwrap();

    pair_desktop_peer(
        &mut client_a,
        &shared_peer_keys,
        "Alice Mac Studio",
        &host_b_id,
        "usr_alice_001",
        Some(&route_b),
    )
    .await;
    client_a
        .call(
            "device.peer.configure",
            json!({
                "deviceId": shared_peer_keys.device_id,
                "peerRoute": route_b,
                "envelopeSecret": b64url(sess.envelope_secret()),
                "envelopeEpoch": sess.envelope_epoch,
            }),
        )
        .await
        .unwrap();

    // 5. Send a cross-computer peer message from Daemon A -> Daemon B.
    let pending = client_a
        .call(
            "orc.peer.send",
            json!({
                "message_id": "two-daemon-pm-1",
                "from_project_id": proj_a,
                "to_project_id": proj_b,
                "to_device_id": shared_peer_keys.device_id,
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
    assert_eq!(arr[0]["from_computer"], "Alice MacBook");
    assert_eq!(
        arr[0]["acked_at"].as_str().unwrap(),
        acked_at,
        "sender acked_at must come from the remote peer's verified receipt"
    );

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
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

    let peer_keys = DeviceKeys::generate();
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
