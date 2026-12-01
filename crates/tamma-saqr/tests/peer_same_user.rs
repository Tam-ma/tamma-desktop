//! Same-user desktop peer verification and `Purpose::DesktopPeer` sealed envelopes in Saqr.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_saqr::backup::KdfParams;
use tamma_saqr::client::PairingClient;
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::qr::PairingQr;
use tamma_saqr::util::{b64url, b64url_decode};
use tamma_saqr::{
    account_subject, codes, null_sink, CommandExecutor, RemoteCommand, Saqr, SaqrConfig,
};

const T0: u64 = 1_800_000_000_000;

#[derive(Default)]
struct Capture {
    commands: Mutex<Vec<RemoteCommand>>,
}

impl CommandExecutor for Capture {
    fn execute(&self, c: &RemoteCommand) -> tamma_saqr::Result<Value> {
        self.commands.lock().unwrap().push(c.clone());
        Ok(json!({"acked": true, "method": c.method}))
    }
}

fn open_host(dir: &std::path::Path, owner: Option<&str>) -> (Saqr, Arc<Capture>) {
    let clock = Arc::new(AtomicU64::new(T0));
    let mut cfg = SaqrConfig::new(dir);
    cfg.clock = Arc::new(move || clock.load(Ordering::SeqCst));
    cfg.backup_params = KdfParams::MIN;
    let saqr = Saqr::open(cfg, null_sink()).unwrap();
    saqr.set_owner_subject(owner.map(account_subject));
    let capture = Arc::new(Capture::default());
    saqr.set_executor(capture.clone());
    (saqr, capture)
}

fn pair_desktop(
    host: &Saqr,
    keys: &DeviceKeys,
    label: &str,
    remote_host_id: &str,
    peer_identity: &str,
) -> tamma_saqr::Result<Value> {
    let start = host.call("device.pair.start", json!({}))?;
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), T0)?;
    let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let client = PairingClient::new(keys, qr, &bundle, label, "macos")?
        .with_desktop_peer(remote_host_id, account_subject(peer_identity));
    let (m1, _init) = client.request(T0)?;
    let hs = host.call("remote.pair.handshake", json!({"message": b64url(&m1)}))?;
    let request_id = hs["requestId"].as_str().unwrap();
    let sas = hs["sas"].as_str().unwrap();
    host.call(
        "device.pair.approve",
        json!({"requestId": request_id, "sas": sas}),
    )
}

#[test]
fn desktop_peer_allows_same_user_and_refuses_other_user() {
    let dir = tempfile::tempdir().unwrap();
    let (host, capture) = open_host(dir.path(), Some("alice@example.com"));

    // 1. Pairing a desktop signed in as Bob onto Alice's host is refused immediately.
    let bob_keys = DeviceKeys::generate();
    let err = pair_desktop(
        &host,
        &bob_keys,
        "Bob MacBook",
        "host-bob",
        "bob@example.com",
    )
    .unwrap_err();
    assert_eq!(err.code, codes::PEER_OWNER_MISMATCH);

    // 2. Pairing Alice's own second computer succeeds.
    let alice_studio = DeviceKeys::generate();
    let approved = pair_desktop(
        &host,
        &alice_studio,
        "Alice Mac Studio",
        "host-studio",
        "alice@example.com",
    )
    .unwrap();
    assert_eq!(approved["status"], "active");

    let alice_sub = account_subject("alice@example.com");
    let bob_sub = account_subject("bob@example.com");

    // Same user passes verification and seals a DesktopPeer envelope.
    let verified = host
        .verify_same_user_peer(&alice_studio.device_id, Some(&alice_sub))
        .unwrap();
    assert_eq!(verified.label, "Alice Mac Studio");
    assert_eq!(verified.device_kind, "desktop");

    // Another user (or signed-out) is refused.
    assert_eq!(
        host.verify_same_user_peer(&alice_studio.device_id, Some(&bob_sub))
            .unwrap_err()
            .code,
        codes::PEER_OWNER_MISMATCH
    );
    assert_eq!(
        host.verify_same_user_peer(&alice_studio.device_id, None)
            .unwrap_err()
            .code,
        codes::SIGN_IN_REQUIRED
    );

    // Seal a DesktopPeer envelope addressed to this host and ingest it as Alice.
    let local_host_id = host.host_id().unwrap();
    let alice_same_host = DeviceKeys::generate();
    pair_desktop(
        &host,
        &alice_same_host,
        "Alice Laptop",
        &local_host_id,
        "alice@example.com",
    )
    .unwrap();
    let cmd_id = uuid::Uuid::now_v7().to_string();
    let (_peer, frame) = host
        .seal_peer_frame(
            &alice_same_host.device_id,
            Some(&alice_sub),
            &cmd_id,
            "peer.message.deliver",
            json!({"message_id": "pm-1", "from_project_id": "p1", "to_project_id": "p2", "text": "hello"}),
            T0 + 60_000,
        )
        .unwrap();

    // Non-peer methods cannot use DesktopPeer envelopes.
    assert_eq!(
        host.seal_peer_frame(
            &alice_same_host.device_id,
            Some(&alice_sub),
            &uuid::Uuid::now_v7().to_string(),
            "orc.prompt",
            json!({}),
            T0 + 60_000,
        )
        .unwrap_err()
        .code,
        codes::METHOD_FORBIDDEN
    );

    // If the host is now signed in as Bob, ingesting Alice's peer envelope is REFUSED.
    host.set_owner_subject(Some(bob_sub));
    let refused = host
        .call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
        .unwrap_err();
    assert_eq!(refused.code, codes::PEER_OWNER_MISMATCH);
    assert!(capture.commands.lock().unwrap().is_empty());

    // Signed in as Alice: ingest succeeds, and redelivery replays idempotently.
    host.set_owner_subject(Some(alice_sub));
    let first = host
        .call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
        .unwrap();
    assert_eq!(first["duplicate"], false);
    assert!(b64url_decode(first["sealedReceipt"].as_str().unwrap()).is_some());

    let second = host
        .call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
        .unwrap();
    assert_eq!(second["duplicate"], true);
    assert_eq!(capture.commands.lock().unwrap().len(), 1);
}
