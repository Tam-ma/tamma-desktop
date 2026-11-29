//! Epic D7 release demo over JSON-RPC: QR pairing → SAS match → explicit approval → Noise IK
//! with a DPoP command → offline envelope ingest with idempotent dedup → immediate revocation
//! that rejects replays → daemon restart with revocation persisted → Argon2id backup export /
//! restore → remote PTY refusal. The phone side is the `tamma_saqr::client` reference client.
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

/// QR → provisional handshake → both screens show the same SAS → host approves.
async fn pair(c: &mut Client, phone: &DeviceKeys) -> (String, String) {
    let started = call(c, "device.pair.start", json!({})).await;
    let qr = PairingQr::parse(started["uri"].as_str().unwrap(), now_ms()).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(started["bundle"].clone()).unwrap();
    let client = PairingClient::new(phone, qr, &bundle, "Demo Phone", "ios").unwrap();
    let (m1, init) = client.request(now_ms()).unwrap();
    let r = call(c, "remote.pair.handshake", json!({"message": b64url(&m1)})).await;
    let reply = PairingClient::read_response(init, &bytes(&r["message"])).unwrap();
    assert_eq!(reply["t"], "pair.pending");
    let host_sas = r["sas"].as_str().unwrap().to_owned();
    let phone_sas = client.sas();
    assert_eq!(host_sas, phone_sas, "both screens show the same code");
    assert_eq!(host_sas.len(), 4);
    (r["requestId"].as_str().unwrap().to_owned(), phone_sas)
}

async fn session(c: &mut Client, phone: &DeviceKeys) -> Result<SessionClient, String> {
    let bundle: HostKeyBundle =
        serde_json::from_value(call(c, "saqr.host.bundle", json!({})).await).unwrap();
    let noise: [u8; 32] = b64url_decode(&bundle.noise_key)
        .unwrap()
        .try_into()
        .unwrap();
    let (m1, pending) = open_session(phone, &bundle.host_id, noise, now_ms(), None).unwrap();
    let r = try_call(c, "remote.session.open", json!({"message": b64url(&m1)})).await?;
    pending
        .finish(&bytes(&r["message"]))
        .map_err(|e| e.code.to_owned())
}

async fn send(
    c: &mut Client,
    s: &mut SessionClient,
    method: &str,
    command_id: &str,
) -> Result<Value, String> {
    let wire = s
        .command(method, json!({"text": "hello"}), command_id, now_ms())
        .unwrap();
    let r = try_call(
        c,
        "remote.frame",
        json!({"sessionId": s.session_id, "records": b64url(&wire)}),
    )
    .await?;
    s.read_reply(&bytes(&r["records"]), now_ms())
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

    // QR pairing → SAS → approval (single use).
    let phone = DeviceKeys::generate();
    let (request_id, sas) = pair(&mut c, &phone).await;
    assert!(
        session(&mut c, &phone).await.is_err(),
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
    let (intruder_request, _) = pair(&mut c, &intruder).await;
    call(
        &mut c,
        "device.pair.reject",
        json!({"requestId": intruder_request}),
    )
    .await;
    assert!(session(&mut c, &intruder).await.is_err());

    // Noise IK + channel-bound DPoP command, committed once under the remote principal.
    let mut s = session(&mut c, &phone).await.unwrap();
    let c1 = cid();
    let r = send(&mut c, &mut s, "orc.prompt", &c1).await.unwrap();
    assert_eq!(r["status"], "committed");
    assert_eq!(r["duplicate"], json!(false));
    let r = send(&mut c, &mut s, "orc.prompt", &c1).await.unwrap();
    assert_eq!(r["duplicate"], json!(true));

    // Remote PTY refusal: raw terminals are never reachable from a phone.
    assert_eq!(
        send(&mut c, &mut s, "pty.write", &cid())
            .await
            .err()
            .as_deref(),
        Some(codes::PTY_FORBIDDEN)
    );

    // Offline envelope ingest with idempotent dedup.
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
    let r = call(
        &mut c,
        "remote.envelope.ingest",
        json!({"frame": b64url(&frame)}),
    )
    .await;
    assert_eq!(r["duplicate"], json!(false));
    let receipt = s
        .open_receipt(&bytes(&r["sealedReceipt"]), now_ms())
        .unwrap();
    assert_eq!(receipt["commandId"], json!(c2));
    let r = call(
        &mut c,
        "remote.envelope.ingest",
        json!({"frame": b64url(&frame)}),
    )
    .await;
    assert_eq!(r["duplicate"], json!(true));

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
    assert_eq!(
        send(&mut c, &mut s, "inbox.list", &cid())
            .await
            .err()
            .as_deref(),
        Some(codes::SESSION_UNKNOWN)
    );
    for f in [&held, &frame] {
        assert_eq!(
            code(
                &mut c,
                "remote.envelope.ingest",
                json!({"frame": b64url(f)})
            )
            .await,
            codes::DEVICE_REVOKED
        );
    }
    assert_eq!(
        session(&mut c, &phone).await.err().as_deref(),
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
    assert_eq!(
        code(
            &mut c,
            "remote.envelope.ingest",
            json!({"frame": b64url(&frame)})
        )
        .await,
        codes::DEVICE_REVOKED
    );
    assert_eq!(
        session(&mut c, &phone).await.err().as_deref(),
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
