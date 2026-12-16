//! Epic D7 release demo over JSON-RPC: QR pairing → SAS match → explicit approval → Noise IK
//! with a DPoP command → offline envelope ingest with idempotent dedup → immediate revocation
//! that rejects replays → daemon restart with revocation persisted → Argon2id backup export /
//! restore → remote PTY refusal. The phone side is the `tamma_saqr::client` reference client.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{json, Value};
use tamma_core::CommandId;
use tamma_saqr::backup::KdfParams;
use tamma_saqr::client::{open_session, PairingClient, SessionClient};
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::qr::PairingQr;
use tamma_saqr::util::{b64url, b64url_decode, now_ms};
use tamma_saqr::{codes, EVENT_TYPES};
use tammad::{Client, RunningDaemon};

/// Each recovery test passphrase is derived from a label, never a literal constant.
fn recovery_phrase(label: &str) -> String {
    format!("demo recovery phrase for {label} with enough length")
}

async fn start(home: &Home) -> RunningDaemon {
    let mut config = home.config();
    config.schedule_tick = None;
    // Fast KDF for tests; production uses the calibrated 64 MiB default.
    config.saqr.backup_params = KdfParams::MIN;
    tammad::start(config).await.unwrap()
}

async fn try_call(c: &mut Client, method: &str, params: Value) -> Result<Value, String> {
    c.call(method, params).await.map_err(|e| {
        e.rpc()
            .and_then(|r| r.data.clone())
            .and_then(|d| d["code"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "UNKNOWN".to_owned())
    })
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    match try_call(c, method, params).await {
        Ok(v) => v,
        Err(code) => panic!("{method} failed: {code}"),
    }
}

async fn code(c: &mut Client, method: &str, params: Value) -> String {
    match try_call(c, method, params).await {
        Ok(_) => "ok".to_owned(),
        Err(code) => code,
    }
}

fn cid() -> String {
    CommandId::generate().to_string()
}

fn bytes(v: &Value) -> Vec<u8> {
    b64url_decode(v.as_str().unwrap()).unwrap()
}

type LanWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws_op(ws: &mut LanWs, op: u8, body: &[u8]) -> Result<Vec<u8>, String> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let mut pkt = Vec::with_capacity(1 + body.len());
    pkt.push(op);
    pkt.extend_from_slice(body);
    ws.send(Message::binary(pkt)).await.unwrap();
    let reply = tokio::time::timeout(WAIT, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data();
    if reply.first() == Some(&op) {
        Ok(reply[1..].to_vec())
    } else {
        Err(String::from_utf8_lossy(&reply[1..]).into_owned())
    }
}

async fn ws_once(url: &str, op: u8, body: &[u8]) -> Result<Vec<u8>, String> {
    let (mut ws, _) = tokio::time::timeout(WAIT, tokio_tungstenite::connect_async(url))
        .await
        .unwrap()
        .unwrap();
    let res = ws_op(&mut ws, op, body).await;
    let _ = ws.close(None).await;
    res
}

async fn wait_lan_url(c: &mut Client) -> String {
    tokio::time::timeout(WAIT, async {
        loop {
            let st = call(c, "remote.status", json!({})).await;
            if let Some(addr) = st["routes"]
                .as_array()
                .and_then(|arr| arr.iter().find(|r| r["kind"] == "lan"))
                .and_then(|r| r["address"].as_str())
                .filter(|a| a.starts_with("ws://127.0.0.1:"))
            {
                break addr.to_owned();
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("LAN gateway did not publish a route")
}

/// QR → provisional handshake over LAN WS → both screens show the same SAS → host approves.
async fn pair(c: &mut Client, lan_url: &str, phone: &DeviceKeys) -> (String, String) {
    let started = call(c, "device.pair.start", json!({})).await;
    let qr = PairingQr::parse(started["uri"].as_str().unwrap(), now_ms()).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(started["bundle"].clone()).unwrap();
    let client = PairingClient::new(phone, qr, &bundle, "Demo Phone", "ios").unwrap();
    let (m1, init) = client.request(now_ms()).unwrap();
    let m2 = ws_once(lan_url, 2, &m1).await.unwrap();
    let reply = PairingClient::read_response(init, &m2).unwrap();
    assert_eq!(reply["t"], "pair.pending");
    let phone_sas = client.sas();
    let pending = call(c, "device.pair.pending", json!({})).await;
    let req = pending["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["deviceId"] == phone.device_id)
        .expect("pending pairing request must appear");
    let host_sas = req["sas"].as_str().unwrap().to_owned();
    assert_eq!(host_sas, phone_sas, "both screens show the same code");
    assert_eq!(host_sas.len(), 4);
    (req["requestId"].as_str().unwrap().to_owned(), phone_sas)
}

async fn session(
    c: &mut Client,
    lan_url: &str,
    phone: &DeviceKeys,
) -> Result<(LanWs, SessionClient), String> {
    let bundle: HostKeyBundle =
        serde_json::from_value(call(c, "saqr.host.bundle", json!({})).await).unwrap();
    let noise: [u8; 32] = b64url_decode(&bundle.noise_key)
        .unwrap()
        .try_into()
        .unwrap();
    let (m1, pending) = open_session(phone, &bundle.host_id, noise, now_ms(), None).unwrap();
    let (mut ws, _) = tokio::time::timeout(WAIT, tokio_tungstenite::connect_async(lan_url))
        .await
        .unwrap()
        .unwrap();
    let m2 = ws_op(&mut ws, 3, &m1).await?;
    let sess = pending.finish(&m2).map_err(|e| e.code.to_owned())?;
    Ok((ws, sess))
}

async fn send(
    ws: &mut LanWs,
    s: &mut SessionClient,
    method: &str,
    command_id: &str,
) -> Result<Value, String> {
    let wire = s
        .command(method, json!({"text": "hello"}), command_id, now_ms())
        .unwrap();
    let reply = ws_op(ws, 4, &wire).await?;
    s.read_reply(&reply, now_ms())
        .map_err(|e| e.code.to_owned())
}

async fn store_events(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        out.extend(page["events"].as_array().unwrap().iter().cloned());
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

#[tokio::test]
async fn saqr_release_demo() {
    let home = Home::new();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let features = c.ack.clone().unwrap().capabilities.features;
    assert!(features.iter().any(|f| f == "saqr"), "saqr advertised");
    // Opt-in: no host identity is minted until remote access is first used.
    let saqr_db = home.root.path().join("saqr").join("saqr.sqlite");
    assert!(!saqr_db.exists());
    assert!(!store_events(&mut c)
        .await
        .iter()
        .any(|e| e["type"] == "REMOTE.IDENTITY.CREATED"));

    let status = call(&mut c, "remote.status", json!({})).await;
    assert!(saqr_db.exists());
    assert_eq!(status["remotePty"], json!(false));
    let host_id = status["hostId"].as_str().unwrap().to_owned();

    // Routes: LAN preferred, then fail over to the relay.
    let routes = call(
        &mut c,
        "remote.route.select",
        json!({"configure": [
            {"kind": "lan", "address": "192.168.1.5:7443"},
            {"kind": "relay", "address": "wss://relay.example.invalid"},
        ], "reports": [
            {"kind": "lan", "healthy": true, "latencyMs": 2},
            {"kind": "relay", "healthy": true},
        ]}),
    )
    .await;
    assert_eq!(routes["selected"]["kind"], "lan");
    let routes = call(
        &mut c,
        "remote.route.select",
        json!({"reports": [{"kind": "lan", "healthy": false}]}),
    )
    .await;
    assert_eq!(routes["selected"]["kind"], "relay");

    // Enable the real LAN WebSocket gateway so pairing, sessions, and offline envelopes use
    // the remote transport (local IPC refuses remote.pair.handshake, remote.session.open, and
    // remote.envelope.ingest).
    call(
        &mut c,
        "remote.config.set",
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0}}),
    )
    .await;
    let lan_url = wait_lan_url(&mut c).await;

    // QR pairing → SAS → approval (single use).
    let phone = DeviceKeys::generate();
    let (request_id, sas) = pair(&mut c, &lan_url, &phone).await;
    assert!(
        session(&mut c, &lan_url, &phone).await.is_err(),
        "no session before approval"
    );
    let approved = call(
        &mut c,
        "device.pair.approve",
        json!({"requestId": request_id, "sas": sas}),
    )
    .await;
    assert_eq!(approved["status"], "active");
    assert_eq!(
        code(
            &mut c,
            "device.pair.approve",
            json!({"requestId": request_id})
        )
        .await,
        codes::NOT_PENDING
    );
    let listed = call(&mut c, "device.list", json!({})).await;
    assert_eq!(listed["devices"][0]["status"], "active");

    // A rejected second phone never becomes a device.
    let intruder = DeviceKeys::generate();
    let (intruder_request, _) = pair(&mut c, &lan_url, &intruder).await;
    call(
        &mut c,
        "device.pair.reject",
        json!({"requestId": intruder_request}),
    )
    .await;
    assert!(session(&mut c, &lan_url, &intruder).await.is_err());

    // Noise IK + channel-bound DPoP command, committed once under the remote principal.
    let (mut ws, mut s) = session(&mut c, &lan_url, &phone).await.unwrap();
    let c1 = cid();
    let r = send(&mut ws, &mut s, "orc.prompt", &c1).await.unwrap();
    assert_eq!(r["status"], "committed");
    assert_eq!(r["duplicate"], json!(false));
    let r = send(&mut ws, &mut s, "orc.prompt", &c1).await.unwrap();
    assert_eq!(r["duplicate"], json!(true));

    // Remote PTY refusal: raw terminals are never reachable from a phone.
    assert_eq!(
        send(&mut ws, &mut s, "pty.write", &cid())
            .await
            .err()
            .as_deref(),
        Some(codes::PTY_FORBIDDEN)
    );

    // Local-only start proposal details are never reachable from a remote Saqr peer.
    assert_eq!(
        send(&mut ws, &mut s, "orc.start_proposal", &cid())
            .await
            .err()
            .as_deref(),
        Some(codes::METHOD_FORBIDDEN)
    );

    // Offline envelope ingest (and pairing/session wire methods) are refused over local IPC and
    // accepted only over the remote gateway/relay transport (`op = 6` on the LAN WebSocket gateway).
    let c2 = cid();
    let frame = s
        .seal_offline(
            "orc.prompt",
            json!({"text": "queued"}),
            &c2,
            now_ms(),
            60_000,
        )
        .unwrap();
    for (method, params) in [
        ("remote.pair.handshake", json!({"message": "AAAA"})),
        ("remote.session.open", json!({"message": "AAAA"})),
        ("remote.envelope.ingest", json!({"frame": b64url(&frame)})),
    ] {
        assert_eq!(
            code(&mut c, method, params).await,
            codes::METHOD_FORBIDDEN,
            "{method} must never be reachable over local IPC"
        );
    }

    let sealed_r1 = ws_once(&lan_url, 6, &frame).await.unwrap();
    let receipt = s.open_receipt(&sealed_r1, now_ms()).unwrap();
    assert_eq!(receipt["commandId"], json!(c2));
    assert_eq!(receipt["duplicate"], json!(false));

    let sealed_r2 = ws_once(&lan_url, 6, &frame).await.unwrap();
    let receipt2 = s.open_receipt(&sealed_r2, now_ms()).unwrap();
    assert_eq!(receipt2["commandId"], json!(c2));
    assert_eq!(receipt2["duplicate"], json!(true));

    // Both commands landed exactly once in the event store under `device:<id>`.
    let events = store_events(&mut c).await;
    let accepted: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "REMOTE.COMMAND.ACCEPTED")
        .collect();
    assert_eq!(accepted.len(), 2, "at-most-once remote execution");
    for e in &accepted {
        assert_eq!(e["payload"]["device_id"], json!(phone.device_id));
        assert!(e["payload"].get("params").is_none(), "content-free audit");
    }

    // Immediate revocation: live session closed, held frames and replays rejected.
    let held = s
        .seal_offline("orc.prompt", json!({}), &cid(), now_ms(), 60_000)
        .unwrap();
    let rev = call(
        &mut c,
        "device.revoke",
        json!({"deviceId": phone.device_id}),
    )
    .await;
    assert_eq!(rev["sessionsClosed"], json!(1));
    // The live socket closes at once, with the reason, before the phone sends anything.
    {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        match tokio::time::timeout(WAIT, ws.next()).await.unwrap() {
            Some(Ok(Message::Close(Some(frame)))) => {
                assert_eq!(frame.reason.as_str(), codes::DEVICE_REVOKED);
            }
            other => panic!("expected the socket to close on revoke, got {other:?}"),
        }
    }
    drop(ws);
    for f in [&held, &frame] {
        assert_eq!(
            ws_once(&lan_url, 6, f).await.unwrap_err(),
            codes::DEVICE_REVOKED
        );
    }
    assert_eq!(
        session(&mut c, &lan_url, &phone).await.err().as_deref(),
        Some(codes::DEVICE_REVOKED)
    );

    // Recovery backup (Argon2id + XChaCha20-Poly1305) before the restart.
    let phrase = recovery_phrase("primary host");
    let exported = call(
        &mut c,
        "backup.export",
        json!({"passphrase": phrase, "includeRegistry": true}),
    )
    .await;
    let container = exported["container"].as_str().unwrap().to_owned();
    assert_eq!(exported["hostId"], json!(host_id));

    // DEVICE.* events folded into the store's paired_devices projection inputs.
    let events = store_events(&mut c).await;
    let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    for t in [
        "REMOTE.IDENTITY.CREATED",
        "DEVICE.PAIRING.REQUESTED",
        "DEVICE.PAIRING.APPROVED",
        "DEVICE.PAIRING.REJECTED",
        "DEVICE.SESSION.STARTED",
        "DEVICE.ACCESS.REVOKED",
        "REMOTE.ROUTE.SELECTED",
        "REMOTE.BACKUP.EXPORTED",
    ] {
        assert!(EVENT_TYPES.contains(&t));
        assert!(types.contains(&t), "{t} missing from the event store");
    }
    for e in events
        .iter()
        .filter(|e| e["type"].as_str().is_some_and(|t| t.starts_with("DEVICE.")))
    {
        assert!(e["payload"]["device_id"].is_string());
        assert!(e["payload"]["status"].is_string());
    }

    // Daemon restart: identity and revocation persist; replay stays rejected.
    drop(c);
    daemon.shutdown().await;
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let status = call(&mut c, "remote.status", json!({})).await;
    assert_eq!(status["hostId"], json!(host_id));
    assert_eq!(status["devices"]["revoked"], json!(1));
    // The root key lives in the keychain (here its stand-in), never in a file.
    assert_eq!(home.saqr_vault.generations("saqr"), vec![1]);
    assert!(!home.root.path().join("saqr").join("saqr.key").exists());
    let lan_url_after = wait_lan_url(&mut c).await;
    assert_eq!(
        ws_once(&lan_url_after, 6, &frame).await.unwrap_err(),
        codes::DEVICE_REVOKED
    );
    assert_eq!(
        session(&mut c, &lan_url_after, &phone)
            .await
            .err()
            .as_deref(),
        Some(codes::DEVICE_REVOKED)
    );
    let replayed = store_events(&mut c).await;
    assert_eq!(
        replayed
            .iter()
            .filter(|e| e["type"] == "REMOTE.COMMAND.ACCEPTED")
            .count(),
        2,
        "no duplicate remote commands after restart"
    );
    drop(c);
    daemon.shutdown().await;

    // Restore onto a fresh machine: confirmation required, wrong phrase refused, identity
    // carried over.
    let fresh = Home::new();
    let daemon = start(&fresh).await;
    let mut c = client(&daemon).await;
    let before = call(&mut c, "remote.status", json!({})).await;
    assert_ne!(before["hostId"], json!(host_id));
    assert_eq!(
        code(
            &mut c,
            "backup.restore",
            json!({"container": container, "passphrase": phrase})
        )
        .await,
        codes::BACKUP_CONFIRM
    );
    let wrong = recovery_phrase("someone else");
    assert_eq!(
        code(
            &mut c,
            "backup.restore",
            json!({"container": container, "passphrase": wrong, "confirm": true})
        )
        .await,
        codes::BACKUP_UNLOCK
    );
    call(
        &mut c,
        "backup.restore",
        json!({"container": container, "passphrase": phrase, "confirm": true}),
    )
    .await;
    let after = call(&mut c, "remote.status", json!({})).await;
    assert_eq!(after["hostId"], json!(host_id));
    assert_eq!(
        after["identityEpoch"].as_u64(),
        before["identityEpoch"].as_u64().map(|e| e + 1)
    );
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test]
async fn an_old_root_key_file_moves_into_the_keychain_at_start() {
    use tamma_connectors::vault::{SecretRef, SecretVault};
    let home = Home::new();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let host_id = call(&mut c, "remote.status", json!({})).await["hostId"].clone();
    assert!(host_id.is_string());
    drop(c);
    daemon.shutdown().await;

    // As an older build left it: the key in `saqr/saqr.key`, nothing in the keychain.
    let slot = SecretRef::local("memory", "saqr", 1);
    let key = home.saqr_vault.resolve("saqr", &slot).unwrap();
    let file = home.root.path().join("saqr").join("saqr.key");
    std::fs::write(&file, hex::decode(key.expose()).unwrap()).unwrap();
    home.saqr_vault.prune("saqr", None).unwrap();

    // The daemon reads the key at start, so the file is gone before any remote call.
    let daemon = start(&home).await;
    assert!(!file.exists());
    assert_eq!(home.saqr_vault.resolve("saqr", &slot).unwrap(), key);
    let mut c = client(&daemon).await;
    let status = call(&mut c, "remote.status", json!({})).await;
    assert_eq!(status["hostId"], host_id, "same host identity");
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test]
async fn the_computer_label_is_a_setting_kept_cleaned_and_sent_as_host_name() {
    let home = Home::new();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let host_name = |v: Value| v["hostName"].clone();
    // Unset: the generic default, never the OS computer name.
    assert!(call(&mut c, "remote.config.get", json!({}))
        .await
        .get("host_label")
        .is_none());
    assert_eq!(
        host_name(call(&mut c, "device.list", json!({})).await),
        "This computer"
    );

    // Stored as paired devices see it: control characters dropped, trimmed.
    let set = call(
        &mut c,
        "remote.config.set",
        json!({"host_label": "  Studio\u{7}  "}),
    )
    .await;
    assert_eq!(set["host_label"], "Studio");
    assert_eq!(
        host_name(call(&mut c, "device.list", json!({})).await),
        "Studio"
    );

    // Settings that leave it out (the Desktop's network settings) keep it.
    call(
        &mut c,
        "remote.config.set",
        json!({"lan": {"enabled": false}, "relay": {"enabled": false}}),
    )
    .await;
    assert_eq!(
        call(&mut c, "remote.config.get", json!({})).await["host_label"],
        "Studio"
    );
    drop(c);
    daemon.shutdown().await;

    // Read back at start, before the first request.
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    assert_eq!(
        host_name(call(&mut c, "device.list", json!({})).await),
        "Studio"
    );

    // Blank or null clears it.
    for clear in [json!("   "), Value::Null] {
        call(&mut c, "remote.config.set", json!({"host_label": "Studio"})).await;
        call(&mut c, "remote.config.set", json!({"host_label": clear})).await;
        assert!(call(&mut c, "remote.config.get", json!({}))
            .await
            .get("host_label")
            .is_none());
        assert_eq!(
            host_name(call(&mut c, "device.list", json!({})).await),
            "This computer"
        );
    }
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test]
async fn a_deleted_root_key_keeps_remote_access_off_and_mints_no_replacement() {
    use tamma_connectors::vault::SecretVault;
    let home = Home::new();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    assert!(call(&mut c, "remote.status", json!({})).await["hostId"].is_string());
    drop(c);
    daemon.shutdown().await;

    // The keychain item is deleted; saqr.sqlite still holds the identity wrapped under it.
    home.saqr_vault.prune("saqr", None).unwrap();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    for _ in 0..2 {
        assert_eq!(
            code(&mut c, "remote.status", json!({})).await,
            codes::ROOT_KEY_MISSING
        );
    }
    assert!(
        home.saqr_vault.generations("saqr").is_empty(),
        "no useless replacement key"
    );
    assert!(!home.root.path().join("saqr").join("saqr.key").exists());
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test]
async fn a_locked_keychain_keeps_remote_access_off_without_a_file() {
    let home = Home::new();
    home.saqr_vault.set_locked(true);
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    assert!(try_call(&mut c, "remote.status", json!({})).await.is_err());
    assert!(!home.root.path().join("saqr").join("saqr.key").exists());
    home.saqr_vault.set_locked(false);
    let status = call(&mut c, "remote.status", json!({})).await;
    assert!(
        status["hostId"].is_string(),
        "opens once the keychain can be read"
    );
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test]
async fn local_pty_lease_semantics_are_unchanged() {
    // The PTY guard only refuses `device:*` principals; a local peer reaches the terminal
    // layer (an unknown terminal is NotFound, not REMOTE.PTY_FORBIDDEN).
    let home = Home::new();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let refusal = code(
        &mut c,
        "pty.lease.acquire",
        json!({"terminal_id": "term-missing"}),
    )
    .await;
    assert_ne!(refusal, codes::PTY_FORBIDDEN);
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test]
async fn lan_phone_pairs_executes_and_resumes_events() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let home = Home::new();
    let mut cfg = home.config();
    cfg.providers.factory = tamma_providers::drivers::ScriptedFactory::new();
    cfg.threads.auto_drive = false;
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = tamma_workflows::ports::ScriptedAgent::new();
    cfg.schedule_tick = None;
    cfg.saqr.backup_params = KdfParams::MIN;
    let daemon = tammad::start(cfg).await.unwrap();
    let mut ipc = client(&daemon).await;
    call(
        &mut ipc,
        "remote.config.set",
        json!({"lan":{"enabled":true,"bind":"127.0.0.1","port":0}}),
    )
    .await;
    let url = tokio::time::timeout(WAIT, async {
        loop {
            let status = call(&mut ipc, "remote.status", json!({})).await;
            if let Some(url) = status["routes"][0]["address"].as_str() {
                break url.to_owned();
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let (mut ws, _) = connect_async(&url).await.unwrap();
    macro_rules! exchange {
        ($op:expr,$body:expr) => {{
            ws.send(Message::binary([&[$op][..], $body].concat()))
                .await
                .unwrap();
            let reply = tokio::time::timeout(WAIT, ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_data();
            assert_eq!(reply[0], $op, "{}", String::from_utf8_lossy(&reply[1..]));
            reply[1..].to_vec()
        }};
    }
    let bundle: HostKeyBundle = serde_json::from_slice(&exchange!(1, &[])).unwrap();
    let start = call(&mut ipc, "device.pair.start", json!({})).await;
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), now_ms()).unwrap();
    assert!(qr.routes.iter().any(|r| r.address == url));
    let phone = DeviceKeys::generate();
    let pairing = PairingClient::new(&phone, qr, &bundle, "Gateway Phone", "android").unwrap();
    let (m1, init) = pairing.request(now_ms()).unwrap();
    let answer = PairingClient::read_response(init, &exchange!(2, &m1)).unwrap();
    call(
        &mut ipc,
        "device.pair.approve",
        json!({"requestId":answer["requestId"],"sas":pairing.sas()}),
    )
    .await;
    let noise = bytes(&json!(bundle.noise_key)).try_into().unwrap();
    let (m1, pending) = open_session(&phone, &bundle.host_id, noise, now_ms(), None).unwrap();
    let mut session = pending.finish(&exchange!(3, &m1)).unwrap();
    macro_rules! command {
        ($method:expr,$params:expr) => {{
            let req = session.command($method, $params, &cid(), now_ms()).unwrap();
            session.read_reply(&exchange!(4, &req), now_ms()).unwrap()["result"].clone()
        }};
    }
    assert_eq!(command!("remote.ping", json!({}))["ok"], true);
    call(&mut ipc, "governance.dial.set", json!({"value": 40})).await;
    let run = call(
        &mut ipc,
        "workflow.start",
        json!({"definition_id": "adl.plan", "project_id": "phone-project"}),
    )
    .await;
    let workflow = json!({"workflow_id": run["workflow_id"]});
    let state = command!("workflow.read", workflow.clone());
    assert_eq!(state["status"], "waiting", "{state}");
    let inbox = command!("inbox.list", workflow.clone());
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "acceptance")
        .unwrap();
    let reason = "Have the project owner review the planned change";
    let decided = command!(
        "task.respond",
        json!({
            "task_id": task["task_id"], "expected_revision": task["revision"],
            "response": "escalate", "reason": reason
        })
    );
    assert_eq!(decided["task"]["state"], "resolved", "{decided}");
    let queued = call(&mut ipc, "task.inbox", workflow).await;
    let next = queued["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["subject"]["escalated_from"] == task["task_id"])
        .unwrap();
    assert_eq!(next["subject"]["escalation_reason"], reason);
    call(
        &mut ipc,
        "provider.account.register",
        json!({
            "instance_id": "phone-test", "driver": "claude", "account": "phone-test",
            "models": ["claude-opus-5-5"]
        }),
    )
    .await;
    common::rank_every_role(&mut ipc, &[("phone-test", "claude-opus-5-5")]).await;
    let invalid_diff = session
        .command(
            "diff.read",
            json!({"checkpoint_id":"missing"}),
            &cid(),
            now_ms(),
        )
        .unwrap();
    assert_eq!(
        ws_op(&mut ws, 4, &invalid_diff).await.unwrap_err(),
        codes::COMMAND_FAILED
    );
    let quota = command!("quota.read", json!({}));
    let local = call(&mut ipc, "provider.quota.snapshot", json!({})).await;
    // Only the allowlisted fields of each account leave: its id, name, provider, availability
    // and limit windows, never its credential generation, plan or model list. (The window
    // fields are pinned in remote_reads.rs; this test account has no windows yet.)
    let account = &local["accounts"][0];
    let remote = &quota["accounts"][0];
    let keys: Vec<&str> = remote
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["instance_id", "projection", "unavailable", "windows"]
    );
    assert_eq!(remote["instance_id"], account["instance_id"]);
    assert_eq!(
        remote["projection"],
        json!({
            "account": account["projection"]["account"],
            "provider": account["projection"]["provider"],
        })
    );
    assert!(account["credential_generation"].is_number());
    let budget = call(&mut ipc, "provider.budget.status", json!({})).await;
    assert_eq!(quota["cost"]["totals"], budget["totals"]);
    assert_eq!(quota["cost"].as_object().map(|c| c.len()), Some(1));

    let thread = call(&mut ipc, "thread.create", json!({"title": "Export review"})).await;
    let thread_id = &thread["thread_id"];
    let before = call(&mut ipc, "thread.get", json!({"thread_id": thread_id})).await;
    let steer = "Retain the export contract";
    let queued = command!(
        "orc.prompt",
        json!({"thread_id":thread_id, "text":"Review the exported file"})
    );
    assert_eq!(queued["work_state"], "working");
    let steered = command!("orc.steer", json!({"thread_id": thread_id, "text": steer}));
    assert_eq!(steered["mode"], "steer");
    let stop = "Wait for the signed invoice";
    let stopped = command!("orc.stop", json!({"thread_id": thread_id, "text": stop}));
    assert_eq!(stopped["mode"], "interrupt");
    let transcript = command!("thread.read", json!({"thread_id": thread_id}));
    let messages = transcript["messages"].as_array().unwrap();
    for expected in [steer, stop] {
        assert!(messages.iter().any(|m| m["text"] == expected), "{expected}");
    }
    let generation = before["thread"]["generation"].as_u64().unwrap();
    let after = call(&mut ipc, "thread.get", json!({"thread_id": thread_id})).await;
    assert_eq!(after["thread"]["generation"], generation + 1);
    // The remote transcript names the thread and its state, but not its folders or options.
    assert_eq!(transcript["thread"]["thread_id"], *thread_id);
    assert_eq!(transcript["thread"]["generation"], generation + 1);
    for local in ["repo_path", "worktree_path", "options"] {
        assert!(transcript["thread"].get(local).is_none(), "{transcript}");
    }

    let cursor = command!("events.resume", json!({}));
    let initial = command!(
        "events.resume",
        json!({"storeId":cursor["storeId"],"after_seq":cursor["seq"],"subscribe":true})
    );
    assert_eq!(initial["snapshot"], false);
    call(
        &mut ipc,
        "command.submit",
        submit_params(
            CommandId::generate(),
            json!([task_event("t-push", "wf-push")]),
        ),
    )
    .await;
    let push = tokio::time::timeout(WAIT, ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data();
    assert_eq!(push[0], 5);
    let update = session.read_reply(&push[1..], now_ms()).unwrap()["result"].clone();
    assert!(update["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "TASK.CREATE.COMPLETED"
            && e["subject"] == json!({"kind": "workflow", "id": "wf-push"})));
    // Turning the LAN gateway off returns before the gateway task stops. The route leaves
    // `remote.status` only after the listener has closed, so wait for that, not for a frame.
    call(&mut ipc, "remote.config.set", json!({})).await;
    tokio::time::timeout(WAIT, async {
        loop {
            let status = call(&mut ipc, "remote.status", json!({})).await;
            let lan_route = status["routes"]
                .as_array()
                .is_some_and(|routes| routes.iter().any(|r| r["kind"] == "lan"));
            if !lan_route {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the LAN route was withdrawn");
    assert!(connect_async(&url).await.is_err());
    // The paired phone's socket closed with the gateway (a frame sent before then is skipped).
    tokio::time::timeout(WAIT, async {
        while let Some(Ok(frame)) = ws.next().await {
            if frame.is_close() {
                break;
            }
        }
    })
    .await
    .expect("the phone's socket was closed");
    daemon.shutdown().await;
}

#[tokio::test]
async fn relay_connects_with_host_proof_and_resyncs_after_disconnect() {
    use futures_util::{SinkExt, StreamExt};
    use tamma_saqr::dpop::{verify_proof, VerifyOptions};
    use tamma_saqr::envelope::*;
    use tokio_tungstenite::{
        accept_hdr_async,
        tungstenite::{
            handshake::server::{Request, Response},
            Message,
        },
    };
    let home = Home::new();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    call(
        &mut c,
        "remote.config.set",
        json!({
            "lan": {"enabled": true, "bind": "127.0.0.1", "port": 0},
            "relay": {"enabled": true, "url": base},
        }),
    )
    .await;
    let lan_url = wait_lan_url(&mut c).await;
    let bundle: HostKeyBundle =
        serde_json::from_value(call(&mut c, "saqr.host.bundle", json!({})).await).unwrap();
    let host =
        tamma_saqr::dpop::jwk_thumbprint(&bytes(&json!(bundle.signing_key)).try_into().unwrap());
    for generation in 1..=2 {
        let (stream, _) = tokio::time::timeout(WAIT, listener.accept())
            .await
            .unwrap()
            .unwrap();
        #[allow(clippy::result_large_err)]
        let check = |req: &Request, res: Response| {
            assert_eq!(req.uri().query(), Some("role=host"));
            assert_eq!(req.uri().path(), format!("/v1/hosts/{host}/connect"));
            let proof = req.headers()["dpop"].to_str().unwrap();
            let opts = VerifyOptions {
                method: "GET",
                url: &format!("{base}{}", req.uri().path()),
                now_ms: now_ms(),
                max_age_ms: 60000,
                max_future_skew_ms: 5000,
                expected_jkt: Some(&host),
                expected_nonce: None,
                expected_ath: None,
            };
            verify_proof(proof, &opts).unwrap();
            assert!(req.headers().contains_key("x-tamma-allowlist-generation"));
            Ok(res)
        };
        let mut ws = accept_hdr_async(stream, check).await.unwrap();
        ws.send(Message::text(
            json!({"v":1,"role":"host","t":"hello","generation":generation}).to_string(),
        ))
        .await
        .unwrap();
        for expected in ["allowlist.sync", "hold.sync"] {
            let msg = tokio::time::timeout(WAIT, ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(msg.to_text().unwrap()).unwrap()["t"],
                expected
            );
        }
        let header = FrameHeader {
            v: 1,
            host_id: host.clone(),
            device_id: "test-phone-id".into(),
            frame_type: FrameType::Pairing,
            holdable: false,
            command_id: None,
            dedupe_key: None,
        };
        ws.send(Message::binary(encode_envelope(&header, &[1]).unwrap()))
            .await
            .unwrap();
        let msg = tokio::time::timeout(WAIT, ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data();
        let reply = decode_envelope(&msg).unwrap();
        assert_eq!(reply.body[0], 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&reply.body[1..]).unwrap()["hostId"],
            bundle.host_id
        );
        if generation == 2 {
            let phone = DeviceKeys::generate();
            let (request, sas) = pair(&mut c, &lan_url, &phone).await;
            call(
                &mut c,
                "device.pair.approve",
                json!({"requestId":request,"sas":sas}),
            )
            .await;
            let (_lan_ws, session) = session(&mut c, &lan_url, &phone).await.unwrap();
            let id = cid();
            let inner = session
                .seal_offline(
                    "orc.prompt",
                    json!({"text":"queued via relay"}),
                    &id,
                    now_ms(),
                    60_000,
                )
                .unwrap();
            let held = FrameHeader {
                device_id: phone.device_id.clone(),
                frame_type: FrameType::Command,
                holdable: true,
                command_id: Some(id.clone()),
                ..header.clone()
            };
            for duplicate in [false, true] {
                ws.send(Message::binary(encode_envelope(&held, &inner).unwrap()))
                    .await
                    .unwrap();
                let mut acknowledged = false;
                tokio::time::timeout(WAIT, async {
                    loop {
                        let msg = ws.next().await.unwrap().unwrap();
                        if let Message::Text(text) = &msg {
                            let control: Value = serde_json::from_str(text).unwrap();
                            if control["t"] == "ack" {
                                assert_eq!(control["acks"][0]["dedupeKey"], id);
                                acknowledged = true;
                            }
                        }
                        if let Message::Binary(bytes) = msg {
                            let outer = decode_envelope(&bytes).unwrap();
                            let receipt = session.open_receipt(outer.body, now_ms()).unwrap();
                            assert_eq!(receipt["commandId"], id);
                            assert_eq!(receipt["duplicate"], duplicate);
                            assert!(acknowledged);
                            break;
                        }
                    }
                })
                .await
                .unwrap();
            }
        }
        ws.close(None).await.unwrap();
    }
    daemon.shutdown().await;
}

/// A start that fails at the socket, after an existing remote-access identity was reopened,
/// releases that runtime so the next start keeps the same identity and mints no second one.
#[tokio::test]
async fn a_failed_bind_releases_the_reopened_remote_identity_for_the_retry() {
    let home = Home::new();
    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let host_id = call(&mut c, "remote.status", json!({})).await["hostId"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(c);
    daemon.shutdown().await;

    let socket = home.root.socket_path();
    std::fs::create_dir(&socket).unwrap();
    let mut config = home.config();
    config.schedule_tick = None;
    config.saqr.backup_params = KdfParams::MIN;
    let error = tammad::start(config).await.unwrap_err();
    assert!(matches!(error, tammad::StartError::Bind(_)), "{error}");
    assert!(tammad::lock::read_pid_info(&home.root).is_none());
    std::fs::remove_dir(&socket).unwrap();

    let daemon = start(&home).await;
    let mut c = client(&daemon).await;
    let status = call(&mut c, "remote.status", json!({})).await;
    assert_eq!(status["hostId"], json!(host_id));
    let identities = store_events(&mut c)
        .await
        .into_iter()
        .filter(|e| e["type"] == "REMOTE.IDENTITY.CREATED")
        .count();
    assert_eq!(identities, 1);
    daemon.shutdown().await;
}
