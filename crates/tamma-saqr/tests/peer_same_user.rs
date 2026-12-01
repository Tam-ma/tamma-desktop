//! Same-user desktop peer verification and `Purpose::DesktopPeer` sealed envelopes in Saqr.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ed25519_dalek::SigningKey;
use serde_json::{json, Value};
use tamma_saqr::backup::KdfParams;
use tamma_saqr::client::{open_session, PairingClient};
use tamma_saqr::keys::{AccountAttestation, DeviceKeys, HostKeyBundle};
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
    host.set_owner_subject(Some(alice_sub.clone()));
    let first = host
        .call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
        .unwrap();
    assert_eq!(first["duplicate"], false);
    let receipt_bytes = b64url_decode(first["sealedReceipt"].as_str().unwrap()).unwrap();

    // Authentic DesktopPeer receipt verifies cleanly; wrong commandId or tampered bytes fail.
    let verified_receipt = host
        .open_peer_receipt(
            &alice_same_host.device_id,
            Some(&alice_sub),
            &cmd_id,
            &receipt_bytes,
        )
        .unwrap();
    assert_eq!(verified_receipt["commandId"], cmd_id);
    assert_eq!(verified_receipt["status"], "committed");
    assert_eq!(
        host.open_peer_receipt(
            &alice_same_host.device_id,
            Some(&alice_sub),
            "wrong-command-id",
            &receipt_bytes
        )
        .unwrap_err()
        .code,
        codes::ENVELOPE_PURPOSE
    );
    let mut tampered = receipt_bytes.clone();
    if let Some(last) = tampered.last_mut() {
        *last ^= 0xff;
    }
    assert!(host
        .open_peer_receipt(
            &alice_same_host.device_id,
            Some(&alice_sub),
            &cmd_id,
            &tampered
        )
        .is_err());

    let second = host
        .call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
        .unwrap();
    assert_eq!(second["duplicate"], true);
    assert_eq!(capture.commands.lock().unwrap().len(), 1);
}

#[test]
fn paired_phone_cannot_verify_seal_or_send_peer_messages_live_or_held() {
    let dir = tempfile::tempdir().unwrap();
    let (host, capture) = open_host(dir.path(), Some("usr_alice_001"));
    let alice_sub = account_subject("usr_alice_001");

    // Pair a phone while Alice is signed in: phones must NEVER be stamped with account_subject.
    let phone = DeviceKeys::generate();
    let start = host.call("device.pair.start", json!({})).unwrap();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), T0).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let client = PairingClient::new(&phone, qr, &bundle, "Alice iPhone", "ios").unwrap();
    let (m1, _init) = client.request(T0).unwrap();
    let hs = host
        .call("remote.pair.handshake", json!({"message": b64url(&m1)}))
        .unwrap();
    let approved = host
        .call(
            "device.pair.approve",
            json!({"requestId": hs["requestId"], "sas": hs["sas"]}),
        )
        .unwrap();
    assert_eq!(approved["status"], "active");

    // Phone fails verify_same_user_peer and seal_peer_frame.
    assert_eq!(
        host.verify_same_user_peer(&phone.device_id, Some(&alice_sub))
            .unwrap_err()
            .code,
        codes::PEER_OWNER_MISMATCH
    );
    assert_eq!(
        host.seal_peer_frame(
            &phone.device_id,
            Some(&alice_sub),
            &uuid::Uuid::now_v7().to_string(),
            "peer.message.deliver",
            json!({}),
            T0 + 60_000,
        )
        .unwrap_err()
        .code,
        codes::PEER_OWNER_MISMATCH
    );

    // Open a live Noise session from the phone.
    let noise_pub: [u8; 32] = b64url_decode(&bundle.noise_key)
        .unwrap()
        .try_into()
        .unwrap();
    let (s_m1, pending) = open_session(&phone, &bundle.host_id, noise_pub, T0, None).unwrap();
    let s_resp = host
        .call("remote.session.open", json!({"message": b64url(&s_m1)}))
        .unwrap();
    let mut session = pending
        .finish(&b64url_decode(s_resp["message"].as_str().unwrap()).unwrap())
        .unwrap();

    // 1. Phone attempting live `peer.message.deliver` is refused!
    let live_cmd_id = uuid::Uuid::now_v7().to_string();
    let wire = session
        .command(
            "peer.message.deliver",
            json!({"message_id": "phone-live-1", "from_project_id": "p1", "to_project_id": "p2", "text": "spoof"}),
            &live_cmd_id,
            T0,
        )
        .unwrap();
    let live_err = host
        .call(
            "remote.frame",
            json!({"sessionId": session.session_id, "records": b64url(&wire)}),
        )
        .unwrap_err();
    assert_eq!(live_err.code, codes::PEER_OWNER_MISMATCH);

    // 2. Phone attempting held offline `peer.message.deliver` is also refused!
    let held_cmd_id = uuid::Uuid::now_v7().to_string();
    let offline = session
        .seal_offline(
            "peer.message.deliver",
            json!({"message_id": "phone-held-1", "from_project_id": "p1", "to_project_id": "p2", "text": "spoof"}),
            &held_cmd_id,
            T0,
            60_000,
        )
        .unwrap();
    let held_err = host
        .call("remote.envelope.ingest", json!({"frame": b64url(&offline)}))
        .unwrap_err();
    assert_eq!(held_err.code, codes::PEER_OWNER_MISMATCH);
    assert!(capture.commands.lock().unwrap().is_empty());
}

#[test]
fn signed_out_desktop_pairing_and_forged_attestations_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    // Host starts SIGNED OUT.
    let (host, _capture) = open_host(dir.path(), None);
    let alice_sub = account_subject("usr_alice_001");
    let bob_sub = account_subject("usr_bob_002");

    // 1. Mallory attempts desktop pairing claiming Alice's subject while Alice is signed out.
    let mallory = DeviceKeys::generate();
    let err = pair_desktop(
        &host,
        &mallory,
        "Mallory Laptop",
        "host-mallory",
        "usr_alice_001",
    )
    .unwrap_err();
    assert_eq!(err.code, codes::SIGN_IN_REQUIRED);

    // Later Alice signs in: Mallory is NOT paired and cannot pass verification.
    host.set_owner_subject(Some(alice_sub.clone()));
    assert_eq!(
        host.verify_same_user_peer(&mallory.device_id, Some(&alice_sub))
            .unwrap_err()
            .code,
        codes::DEVICE_UNKNOWN
    );

    // 2. Install an account attestation verifier key on the host.
    let issuer = SigningKey::from_bytes(&[7u8; 32]);
    let rogue_issuer = SigningKey::from_bytes(&[9u8; 32]);
    host.set_account_verifier(Some(issuer.verifying_key()));

    // Unattested wire claim is refused with PEER_OWNER_MISMATCH.
    let err_unattested = pair_desktop(
        &host,
        &mallory,
        "Mallory Laptop",
        "host-mallory",
        "usr_alice_001",
    )
    .unwrap_err();
    assert_eq!(err_unattested.code, codes::PEER_OWNER_MISMATCH);

    // Helper to attempt desktop handshake with an explicit attestation.
    let try_attested_handshake = |keys: &DeviceKeys, att: AccountAttestation| {
        let start = host.call("device.pair.start", json!({})).unwrap();
        let qr = PairingQr::parse(start["uri"].as_str().unwrap(), T0).unwrap();
        let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
        let client = PairingClient::new(keys, qr, &bundle, "Peer Mac", "macos")
            .unwrap()
            .with_desktop_peer_attestation(att);
        let (m1, _init) = client.request(T0).unwrap();
        host.call("remote.pair.handshake", json!({"message": b64url(&m1)}))
    };

    // Forged signature (wrong issuer key) is refused.
    let forged = AccountAttestation::sign(
        &rogue_issuer,
        &alice_sub,
        &mallory.device_id,
        "host-mallory",
        mallory.jkt(),
        T0 - 1_000,
        T0 + 60_000,
    );
    assert_eq!(
        try_attested_handshake(&mallory, forged).unwrap_err().code,
        codes::PEER_OWNER_MISMATCH
    );

    // Validly signed attestation for Bob is refused on Alice's host.
    let bob_att = AccountAttestation::sign(
        &issuer,
        &bob_sub,
        &mallory.device_id,
        "host-mallory",
        mallory.jkt(),
        T0 - 1_000,
        T0 + 60_000,
    );
    assert_eq!(
        try_attested_handshake(&mallory, bob_att).unwrap_err().code,
        codes::PEER_OWNER_MISMATCH
    );

    // Validly signed attestation for Alice's Studio succeeds, and requires SAS confirmation.
    let studio = DeviceKeys::generate();
    let alice_att = AccountAttestation::sign(
        &issuer,
        &alice_sub,
        &studio.device_id,
        "host-studio",
        studio.jkt(),
        T0 - 1_000,
        T0 + 60_000,
    );
    let hs = try_attested_handshake(&studio, alice_att).unwrap();
    // Approving a desktop peer without SAS confirmation is refused.
    assert_eq!(
        host.call("device.pair.approve", json!({"requestId": hs["requestId"]}))
            .unwrap_err()
            .code,
        codes::SAS_MISMATCH
    );
    let approved = host
        .call(
            "device.pair.approve",
            json!({"requestId": hs["requestId"], "sas": hs["sas"]}),
        )
        .unwrap();
    assert_eq!(approved["status"], "active");
    let verified = host
        .verify_same_user_peer(&studio.device_id, Some(&alice_sub))
        .unwrap();
    assert_eq!(verified.device_kind, "desktop");
    assert_eq!(verified.remote_host_id.as_deref(), Some("host-studio"));
}
