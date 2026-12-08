//! Issue #288: computer pairing goes both ways, and both computers keep what they need to open a
//! Noise IK session to the other after a restart.
use super::*;

use tamma_saqr::client::{open_pairing_session, SessionClient};
use tamma_saqr::keys::{HostIdentity, VerifiedHostKeys};
use tamma_saqr::OutboundDesktopPeer;

const ALICE: &str = "alice@example.com";
const ROUTE: &str = "ws://127.0.0.1:9/saqr";

/// A computer that asked to join another and was approved there with the SAS. Its first
/// session, which carries the two-way exchange, has not run yet.
pub(crate) struct Joined {
    pub keys: DeviceKeys,
    pub remote: VerifiedHostKeys,
    pub remote_host_id: String,
}

/// `a` joins `b`: pairing link, provisional handshake, SAS approval on `b`.
pub(crate) fn join(a: &Saqr, b: &Saqr, now: u64) -> Joined {
    let start = b.call("device.pair.start", json!({})).unwrap();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), now).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let remote = bundle
        .verify(
            &qr.host_id,
            &qr.host_signing_fingerprint,
            &qr.host_noise_fingerprint,
        )
        .unwrap();
    let remote_host_id = qr.host_id.clone();
    let keys = DeviceKeys::generate();
    let (m1, _init) = PairingClient::new(&keys, qr, &bundle, "Laptop", "macos")
        .unwrap()
        .with_desktop_peer(a.host_id().unwrap(), a.owner_subject().unwrap())
        .request(now)
        .unwrap();
    let hs = b
        .call("remote.pair.handshake", json!({"message": b64url(&m1)}))
        .unwrap();
    b.call(
        "device.pair.approve",
        json!({"requestId": hs["requestId"], "sas": hs["sas"]}),
    )
    .unwrap();
    Joined {
        keys,
        remote,
        remote_host_id,
    }
}

/// The joining computer's first session to `b`, carrying `offer`.
pub(crate) fn first_session(
    b: &Saqr,
    joined: &Joined,
    now: u64,
    offer: &Value,
) -> tamma_saqr::Result<SessionClient> {
    let (m1, pending) = open_pairing_session(
        &joined.keys,
        &joined.remote_host_id,
        joined.remote.noise,
        now,
        offer,
    )?;
    let opened = b.call("remote.session.open", json!({"message": b64url(&m1)}))?;
    pending.finish(&b64url_decode(opened["message"].as_str().unwrap()).unwrap())
}

pub(crate) fn register(
    a: &Saqr,
    joined: &Joined,
    session: &SessionClient,
) -> tamma_saqr::Result<Value> {
    a.register_outbound_desktop_peer(&OutboundDesktopPeer {
        local_keys: &joined.keys,
        label: "Studio",
        platform: "macos",
        remote_host_keys: joined.remote,
        peer_route: ROUTE,
        session,
    })
}

/// A full two-way pairing: `a` joins `b`. Returns `a`'s device keys for the pair.
pub(crate) fn pair(a: &Saqr, b: &Saqr) -> (DeviceKeys, Value) {
    let joined = join(a, b, T0);
    let session = first_session(
        b,
        &joined,
        T0,
        &a.peer_pairing_offer(&joined.remote_host_id, &joined.keys)
            .unwrap(),
    )
    .unwrap();
    let registered = register(a, &joined, &session).unwrap();
    (joined.keys, registered)
}

/// Turns a row into one paired before #288 (one way, no pins, no device keys).
pub(crate) fn forget_two_way(dir: &std::path::Path, device_id: &str) {
    rusqlite::Connection::open(dir.join("saqr.sqlite"))
        .unwrap()
        .execute(
            "UPDATE devices SET remote_signing_public = NULL, remote_noise_public = NULL, brain_device_id = NULL,
               peer_relay_handle = NULL, peer_relay_key = NULL, local_noise_key = NULL WHERE device_id = ?1",
            [device_id],
        )
        .unwrap();
}

fn with_brain_id(host: Saqr, id: &'static str) -> Saqr {
    host.set_local_device(Arc::new(move || Some(id.to_owned())));
    host
}

/// A fresh Noise IK session from `from` to `to` for the pair, opened from stored keys only.
fn session_to(from: &Saqr, to: &Saqr, device_id: &str) -> tamma_saqr::Result<SessionClient> {
    let owner = account_subject(ALICE);
    let (m1, pending) = from.open_peer_session(device_id, Some(&owner), None)?;
    let opened = to.call("remote.session.open", json!({"message": b64url(&m1)}))?;
    pending.finish(&b64url_decode(opened["message"].as_str().unwrap()).unwrap())
}

/// A held peer envelope from `from` to `to`, and its authenticated receipt.
fn envelope_to(from: &Saqr, to: &Saqr, device_id: &str, text: &str) -> tamma_saqr::Result<Value> {
    let owner = account_subject(ALICE);
    let command_id = uuid::Uuid::now_v7().to_string();
    let (_, frame) = from.seal_peer_frame(
        device_id,
        Some(&owner),
        &command_id,
        "peer.message.deliver",
        json!({"message_id": command_id, "from_project_id": "p1", "to_project_id": "p2", "text": text}),
        T0 + 60_000,
    )?;
    let ingested = to.call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))?;
    from.open_peer_receipt(
        device_id,
        Some(&owner),
        &command_id,
        &b64url_decode(ingested["sealedReceipt"].as_str().unwrap()).unwrap(),
    )
}

/// A live command over an open session, and its decoded reply.
fn live(to: &Saqr, session: &mut SessionClient, text: &str) -> Value {
    let wire = session
        .command(
            "peer.message.deliver",
            json!({"message_id": "live", "from_project_id": "p1", "to_project_id": "p2", "text": text}),
            &uuid::Uuid::now_v7().to_string(),
            T0,
        )
        .unwrap();
    let reply = to
        .call(
            "remote.frame",
            json!({"sessionId": session.session_id, "records": b64url(&wire)}),
        )
        .unwrap();
    session
        .read_reply(
            &b64url_decode(reply["records"].as_str().unwrap()).unwrap(),
            T0,
        )
        .unwrap()
}

type Row = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    bool,
);

fn row(dir: &std::path::Path, device_id: &str) -> Row {
    rusqlite::Connection::open(dir.join("saqr.sqlite"))
        .unwrap()
        .query_row(
            "SELECT jkt, noise_public, remote_host_id, remote_signing_public, remote_noise_public, brain_device_id,
               peer_relay_handle, peer_relay_key IS NOT NULL, local_noise_key IS NOT NULL
             FROM devices WHERE device_id = ?1",
            [device_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .unwrap()
}

fn host_keys(host: &Saqr) -> (String, String) {
    let bundle: HostKeyBundle =
        serde_json::from_value(host.call("saqr.host.bundle", json!({})).unwrap()).unwrap();
    (bundle.signing_key, bundle.noise_key)
}

#[test]
fn both_computers_keep_the_symmetric_row_and_reach_each_other_after_both_restart() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = with_brain_id(open_host(dir_a.path(), Some(ALICE)).0, "dev-aaaa-0001");
    let b = with_brain_id(open_host(dir_b.path(), Some(ALICE)).0, "dev-bbbb-0002");
    let (a_host, b_host) = (a.host_id().unwrap(), b.host_id().unwrap());
    let (a_signing, a_noise) = host_keys(&a);
    let (b_signing, b_noise) = host_keys(&b);

    let (keys, registered) = pair(&a, &b);
    let id = keys.device_id.clone();
    assert_eq!(registered["twoWay"], true);
    assert_eq!(registered["remoteHostId"], b_host.as_str());

    // Each side pins the other's host keys, its Tamma device id and its mailbox, and keeps its
    // own device keys for the pair wrapped.
    let on_a = row(dir_a.path(), &id);
    let on_b = row(dir_b.path(), &id);
    assert_eq!(on_a.2.as_deref(), Some(b_host.as_str()));
    assert_eq!(on_a.3.as_deref(), Some(b_signing.as_str()));
    assert_eq!(on_a.4.as_deref(), Some(b_noise.as_str()));
    assert_eq!(on_a.5.as_deref(), Some("dev-bbbb-0002"));
    assert_eq!(on_a.6, Some(b.relay_handle().unwrap()));
    assert!(on_a.7 && on_a.8);
    assert_eq!(on_b.2.as_deref(), Some(a_host.as_str()));
    assert_eq!(on_b.3.as_deref(), Some(a_signing.as_str()));
    assert_eq!(on_b.4.as_deref(), Some(a_noise.as_str()));
    assert_eq!(on_b.5.as_deref(), Some("dev-aaaa-0001"));
    assert_eq!(on_b.6, Some(a.relay_handle().unwrap()));
    assert!(on_b.7 && on_b.8);
    // B admits A's device key; A admits the device key B minted for the pair.
    assert_eq!(on_b.0, keys.jkt());
    assert_eq!(on_b.1, b64url(&keys.noise_public()));
    assert_ne!(on_a.0, keys.jkt());
    assert_ne!(on_a.1, on_b.1);
    assert!(a.peer_is_two_way(&id).unwrap() && b.peer_is_two_way(&id).unwrap());

    // No private key or envelope secret is stored in the clear on either side.
    let a_noise_secret = keys.noise_secret().to_bytes();
    let a_seed = keys.signing_seed();
    for dir in [dir_a.path(), dir_b.path()] {
        let db = std::fs::read(dir.join("saqr.sqlite")).unwrap();
        let wal = std::fs::read(dir.join("saqr.sqlite-wal")).unwrap_or_default();
        for bytes in [&db, &wal] {
            for secret in [&a_noise_secret[..], &a_seed[..]] {
                assert!(!bytes.windows(32).any(|w| w == secret));
                let encoded = b64url(secret);
                assert!(!String::from_utf8_lossy(bytes).contains(&encoded));
            }
        }
    }

    // Both computers restart: fresh services over the same databases and keychains.
    drop(a);
    drop(b);
    let (a, a_capture) = open_host(dir_a.path(), Some(ALICE));
    let (b, b_capture) = open_host(dir_b.path(), Some(ALICE));

    // A -> B: a fresh Noise IK session from stored keys, a live command, a held envelope.
    let mut ab = session_to(&a, &b, &id).unwrap();
    assert_eq!(live(&b, &mut ab, "live a to b")["status"], "committed");
    let receipt = envelope_to(&a, &b, &id, "held a to b").unwrap();
    assert_eq!(receipt["status"], "committed");

    // B -> A: the same, the other way.
    let mut ba = session_to(&b, &a, &id).unwrap();
    assert_eq!(live(&a, &mut ba, "live b to a")["status"], "committed");
    let receipt = envelope_to(&b, &a, &id, "held b to a").unwrap();
    assert_eq!(receipt["status"], "committed");

    // One shared envelope secret for the pair, granted both ways.
    assert_eq!(ab.envelope_secret(), ba.envelope_secret());
    let texts = |c: &Capture| {
        c.commands
            .lock()
            .unwrap()
            .iter()
            .map(|c| {
                assert_eq!(c.device_id, id);
                c.params["text"].as_str().unwrap().to_owned()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(&b_capture), ["live a to b", "held a to b"]);
    assert_eq!(texts(&a_capture), ["live b to a", "held b to a"]);
}

#[test]
fn a_revoked_peer_stays_refused_both_ways_after_a_restart() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let (b, _) = open_host(dir_b.path(), Some(ALICE));
    let (keys, _) = pair(&a, &b);
    let id = keys.device_id;
    b.call("device.revoke", json!({"deviceId": id})).unwrap();
    drop(a);
    drop(b);
    let (a, a_capture) = open_host(dir_a.path(), Some(ALICE));
    let (b, b_capture) = open_host(dir_b.path(), Some(ALICE));

    // B no longer reaches A from its side, and its keys for the pair are gone.
    assert_eq!(
        b.open_peer_session(&id, Some(&account_subject(ALICE)), None)
            .unwrap_err()
            .code,
        codes::DEVICE_REVOKED
    );
    assert!(!b.peer_is_two_way(&id).unwrap());
    assert_eq!(pins(dir_b.path(), &id), (None, None, None));
    // A still holds its row, but B refuses its session and its envelopes.
    assert_eq!(
        session_to(&a, &b, &id).unwrap_err().code,
        codes::DEVICE_REVOKED
    );
    assert_eq!(
        envelope_to(&a, &b, &id, "after revoke").unwrap_err().code,
        codes::DEVICE_REVOKED
    );
    assert!(a_capture.commands.lock().unwrap().is_empty());
    assert!(b_capture.commands.lock().unwrap().is_empty());
}

#[test]
fn the_exchange_refuses_tampered_or_foreign_keys_and_answers_a_repeat_the_same_way() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let (b, _) = open_host(dir_b.path(), Some(ALICE));
    let joined = join(&a, &b, T0);
    let offer = a
        .peer_pairing_offer(&joined.remote_host_id, &joined.keys)
        .unwrap();

    // A Noise key swapped into A's signed bundle breaks its signature.
    let mut swapped = offer.clone();
    swapped["hostBundle"]["noiseKey"] = json!(b64url(&DeviceKeys::generate().noise_public()));
    assert_eq!(
        first_session(&b, &joined, T0, &swapped).unwrap_err().code,
        codes::BUNDLE_INVALID
    );
    // A validly signed bundle of another computer is not the computer that asked to pair.
    let mut foreign = offer.clone();
    foreign["hostBundle"] = json!(HostIdentity::generate().bundle());
    assert_eq!(
        first_session(&b, &joined, T0, &foreign).unwrap_err().code,
        codes::PAIRING_KEY_MISMATCH
    );
    // A bundle re-signed under A's host id by another key fails A's host-key proof.
    let mut forged = offer.clone();
    let impostor = HostIdentity::from_secrets(&a.host_id().unwrap(), &[3; 32], &[4; 32]);
    forged["hostBundle"] = json!(impostor.bundle());
    assert_eq!(
        first_session(&b, &joined, T0, &forged).unwrap_err().code,
        codes::PAIRING_KEY_MISMATCH
    );
    // So does an offer with no proof, or one A signed for another pairing.
    let mut unproven = offer.clone();
    unproven.as_object_mut().unwrap().remove("proof");
    assert_eq!(
        first_session(&b, &joined, T0, &unproven).unwrap_err().code,
        codes::PAIRING_KEY_MISMATCH
    );
    let other = join(&a, &b, T0);
    let for_other = a
        .peer_pairing_offer(&other.remote_host_id, &other.keys)
        .unwrap();
    assert_eq!(
        first_session(&b, &joined, T0, &for_other).unwrap_err().code,
        codes::PAIRING_KEY_MISMATCH
    );
    // B's own bundle replayed back to it is refused.
    let mut own = offer.clone();
    own["hostBundle"] = b.call("saqr.host.bundle", json!({})).unwrap();
    assert_eq!(
        first_session(&b, &joined, T0, &own).unwrap_err().code,
        codes::PAIRING_KEY_MISMATCH
    );
    // An unknown exchange version.
    let mut newer = offer.clone();
    newer["v"] = json!(2);
    assert_eq!(
        first_session(&b, &joined, T0, &newer).unwrap_err().code,
        codes::INVALID_PARAMS
    );
    assert!(!b.peer_is_two_way(&joined.keys.device_id).unwrap());

    // The honest offer is pinned; a repeat (a retried completion) gets the same answer.
    let first = first_session(&b, &joined, T0, &offer).unwrap();
    let again = first_session(&b, &joined, T0, &offer).unwrap();
    assert_eq!(first.reciprocal(), again.reciprocal());
    // Once pinned, the other keys are refused even when validly signed.
    assert_eq!(
        first_session(&b, &joined, T0, &forged).unwrap_err().code,
        codes::PAIRING_KEY_MISMATCH
    );

    // A refuses a dishonest computer's answer: changed, echoed back, or for another account.
    let dishonest = HostIdentity::generate();
    let honest_answer = json!({
        "v": 1,
        "hostId": dishonest.host_id(),
        "deviceId": joined.keys.device_id,
        "accountSubject": account_subject(ALICE),
        "jwk": {"kty": "OKP", "crv": "Ed25519", "x": b64url(&DeviceKeys::generate().signing_public())},
        "noisePublic": b64url(&DeviceKeys::generate().noise_public()),
    });
    let answered = |edit: &dyn Fn(&mut Value)| {
        let mut answer = honest_answer.clone();
        edit(&mut answer);
        let (session, joined_dishonest) = answer_from(&dishonest, &joined.keys, answer);
        register(&a, &joined_dishonest, &session).map(|_| ())
    };
    assert_eq!(
        answered(&|g| g["hostId"] = json!("host-someone-else"))
            .unwrap_err()
            .code,
        codes::PAIRING_KEY_MISMATCH
    );
    assert_eq!(
        answered(&|g| g["deviceId"] = json!("device-someone-else"))
            .unwrap_err()
            .code,
        codes::PAIRING_KEY_MISMATCH
    );
    let own_noise = b64url(&joined.keys.noise_public());
    assert_eq!(
        answered(&|g| g["noisePublic"] = json!(own_noise))
            .unwrap_err()
            .code,
        codes::PAIRING_KEY_MISMATCH
    );
    assert_eq!(
        answered(&|g| g["accountSubject"] = json!(account_subject("bob@example.com")))
            .unwrap_err()
            .code,
        codes::PEER_OWNER_MISMATCH
    );
    assert_eq!(
        answered(&|g| g["jwk"]["x"] = json!("short"))
            .unwrap_err()
            .code,
        codes::INVALID_PARAMS
    );
    assert_eq!(
        answered(&|g| g["v"] = json!(2)).unwrap_err().code,
        codes::INVALID_PARAMS
    );
    assert!(!a.peer_is_two_way(&joined.keys.device_id).unwrap());
    // A computer from before two-way pairing answers nothing: A refuses to pair one way.
    let plain = {
        let (m1, pending) = open_session(
            &joined.keys,
            &joined.remote_host_id,
            joined.remote.noise,
            T0,
            None,
        )
        .unwrap();
        let opened = b
            .call("remote.session.open", json!({"message": b64url(&m1)}))
            .unwrap();
        pending
            .finish(&b64url_decode(opened["message"].as_str().unwrap()).unwrap())
            .unwrap()
    };
    assert!(plain.reciprocal().is_none());
    assert_eq!(
        register(&a, &joined, &plain).unwrap_err().code,
        codes::DEVICE_REPAIR_REQUIRED
    );
    assert!(!a.peer_is_two_way(&joined.keys.device_id).unwrap());

    register(&a, &joined, &first).unwrap();
    assert!(a.peer_is_two_way(&joined.keys.device_id).unwrap());

    // A's pins tampered at rest: B can't read the session, so nothing opens.
    rusqlite::Connection::open(dir_a.path().join("saqr.sqlite"))
        .unwrap()
        .execute(
            "UPDATE devices SET remote_noise_public = ?2 WHERE device_id = ?1",
            [
                joined.keys.device_id.clone(),
                b64url(&DeviceKeys::generate().noise_public()),
            ],
        )
        .unwrap();
    assert!(session_to(&a, &b, &joined.keys.device_id).is_err());
}

/// A first session answered by a computer the test controls (its host key is `host`), with
/// `answer` as its half of the exchange: what a dishonest or buggy computer could send.
fn answer_from(host: &HostIdentity, keys: &DeviceKeys, answer: Value) -> (SessionClient, Joined) {
    answer_from_at(host, keys, answer, 1)
}

/// [`answer_from`], granting `generation` (and the same envelope epoch).
fn answer_from_at(
    host: &HostIdentity,
    keys: &DeviceKeys,
    answer: Value,
    generation: u64,
) -> (SessionClient, Joined) {
    use tamma_saqr::noise::{prologue, Responder};
    let (m1, pending) =
        open_pairing_session(keys, host.host_id(), host.noise_public(), T0, &json!({})).unwrap();
    let mut responder = Responder::new(host.noise_secret(), &prologue(host.host_id()));
    responder.read_message1(&m1).unwrap();
    let grant = json!({
        "t": "session.ok",
        "sessionId": "session-forged-0001",
        "generation": generation,
        "bindingNonce": "nonce-forged-0001",
        "envelope": {"epoch": generation, "secret": b64url(&[5; 32])},
        "reciprocal": answer,
    });
    let (m2, _) = responder
        .write_message2(&serde_json::to_vec(&grant).unwrap())
        .unwrap();
    let joined = Joined {
        keys: DeviceKeys::from_seeds(
            &keys.device_id,
            &keys.signing_seed(),
            &keys.noise_secret().to_bytes(),
        ),
        remote: VerifiedHostKeys {
            signing: host.signing_public(),
            noise: host.noise_public(),
        },
        remote_host_id: host.host_id().to_owned(),
    };
    (pending.finish(&m2).unwrap(), joined)
}

#[test]
fn the_exchange_needs_the_same_account_on_both_sides() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let (b, _) = open_host(dir_b.path(), Some(ALICE));
    let joined = join(&a, &b, T0);
    let offer = a
        .peer_pairing_offer(&joined.remote_host_id, &joined.keys)
        .unwrap();

    // An offer claiming another account.
    let mut other = offer.clone();
    other["accountSubject"] = json!(account_subject("bob@example.com"));
    assert_eq!(
        first_session(&b, &joined, T0, &other).unwrap_err().code,
        codes::PEER_OWNER_MISMATCH
    );
    // B signed in to another account since approving.
    b.set_owner_subject(Some(account_subject("bob@example.com")));
    assert_eq!(
        first_session(&b, &joined, T0, &offer).unwrap_err().code,
        codes::PEER_OWNER_MISMATCH
    );
    // B signed out.
    b.set_owner_subject(None);
    assert_eq!(
        first_session(&b, &joined, T0, &offer).unwrap_err().code,
        codes::SIGN_IN_REQUIRED
    );
    b.set_owner_subject(Some(account_subject(ALICE)));
    let session = first_session(&b, &joined, T0, &offer).unwrap();
    // A signed in to another account before finishing.
    a.set_owner_subject(Some(account_subject("bob@example.com")));
    assert_eq!(
        register(&a, &joined, &session).unwrap_err().code,
        codes::PEER_OWNER_MISMATCH
    );
    a.set_owner_subject(None);
    assert_eq!(
        register(&a, &joined, &session).unwrap_err().code,
        codes::SIGN_IN_REQUIRED
    );
    assert_eq!(
        a.peer_pairing_offer(&joined.remote_host_id, &joined.keys)
            .unwrap_err()
            .code,
        codes::SIGN_IN_REQUIRED
    );
    a.set_owner_subject(Some(account_subject(ALICE)));
    register(&a, &joined, &session).unwrap();
}

#[test]
fn a_late_or_replayed_offer_is_refused() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let (b, _, b_clock) = open_host_at(dir_b.path(), Some(ALICE), T0);
    let joined = join(&a, &b, T0);
    let offer = a
        .peer_pairing_offer(&joined.remote_host_id, &joined.keys)
        .unwrap();

    // A replayed first message (same DPoP proof) is refused, the offer with it.
    let (m1, _pending) = open_pairing_session(
        &joined.keys,
        &joined.remote_host_id,
        joined.remote.noise,
        T0,
        &offer,
    )
    .unwrap();
    b.call("remote.session.open", json!({"message": b64url(&m1)}))
        .unwrap();
    assert_eq!(
        b.call("remote.session.open", json!({"message": b64url(&m1)}))
            .unwrap_err()
            .code,
        codes::DPOP_REPLAY
    );

    // An offer that arrives after the pairing window, on a pair not completed in time.
    let late = join(&a, &b, T0);
    let later = T0 + tamma_saqr::qr::PAIRING_TTL_MS + 1;
    b_clock.store(later, Ordering::SeqCst);
    let late_offer = a
        .peer_pairing_offer(&late.remote_host_id, &late.keys)
        .unwrap();
    assert_eq!(
        first_session(&b, &late, later, &late_offer)
            .unwrap_err()
            .code,
        codes::INVITATION_EXPIRED
    );
    assert!(!b.peer_is_two_way(&late.keys.device_id).unwrap());
    // The pair completed in time still answers its own offer.
    assert!(first_session(&b, &joined, later, &offer).is_ok());
}

#[test]
fn rows_paired_one_way_must_pair_again_and_phones_never_offer() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let (b, _) = open_host(dir_b.path(), Some(ALICE));
    let (keys, _) = pair(&a, &b);
    forget_two_way(dir_a.path(), &keys.device_id);
    drop(a);
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    assert!(!a.peer_is_two_way(&keys.device_id).unwrap());
    assert_eq!(
        a.open_peer_session(&keys.device_id, Some(&account_subject(ALICE)), None)
            .unwrap_err()
            .code,
        codes::DEVICE_REPAIR_REQUIRED
    );

    // A paired phone that sends an offer is refused outright.
    let phone = DeviceKeys::generate();
    let start = b.call("device.pair.start", json!({})).unwrap();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), T0).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let remote = bundle
        .verify(
            &qr.host_id,
            &qr.host_signing_fingerprint,
            &qr.host_noise_fingerprint,
        )
        .unwrap();
    let host_id = qr.host_id.clone();
    let (m1, _) = PairingClient::new(&phone, qr, &bundle, "Phone", "ios")
        .unwrap()
        .request(T0)
        .unwrap();
    let hs = b
        .call("remote.pair.handshake", json!({"message": b64url(&m1)}))
        .unwrap();
    b.call(
        "device.pair.approve",
        json!({"requestId": hs["requestId"], "sas": hs["sas"]}),
    )
    .unwrap();
    let joined = Joined {
        keys: phone,
        remote,
        remote_host_id: host_id,
    };
    assert_eq!(
        first_session(
            &b,
            &joined,
            T0,
            &a.peer_pairing_offer(&joined.remote_host_id, &joined.keys)
                .unwrap()
        )
        .unwrap_err()
        .code,
        codes::PEER_OWNER_MISMATCH
    );
}

#[test]
fn debug_output_of_the_registration_carries_no_secret() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let (b, _) = open_host(dir_b.path(), Some(ALICE));
    let joined = join(&a, &b, T0);
    let session = first_session(
        &b,
        &joined,
        T0,
        &a.peer_pairing_offer(&joined.remote_host_id, &joined.keys)
            .unwrap(),
    )
    .unwrap();
    let shown = format!(
        "{:?}",
        OutboundDesktopPeer {
            local_keys: &joined.keys,
            label: "Studio",
            platform: "macos",
            remote_host_keys: joined.remote,
            peer_route: ROUTE,
            session: &session,
        }
    );
    for secret in [
        b64url(session.envelope_secret()),
        b64url(&joined.keys.noise_secret().to_bytes()),
        b64url(joined.keys.signing_seed().as_slice()),
    ] {
        assert!(!shown.contains(&secret), "{shown}");
    }
    assert!(shown.contains(&joined.keys.device_id));
}

/// `(remote_signing_public, remote_noise_public, brain_device_id)` of a row.
fn pins(
    dir: &std::path::Path,
    device_id: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    rusqlite::Connection::open(dir.join("saqr.sqlite"))
        .unwrap()
        .query_row(
            "SELECT remote_signing_public, remote_noise_public, brain_device_id FROM devices WHERE device_id = ?1",
            [device_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

#[test]
fn a_restored_identity_drops_every_pin_and_key_of_the_pair() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let (b, _) = open_host(dir_b.path(), Some(ALICE));
    let b = with_brain_id(b, "dev-bbbb-0002");
    let a = with_brain_id(a, "dev-aaaa-0001");
    let (keys, _) = pair(&a, &b);
    assert!(pins(dir_b.path(), &keys.device_id).2.is_some());
    let pass = "correct horse battery staple";
    let container = b
        .call(
            "backup.export",
            json!({"passphrase": pass, "includeRegistry": true}),
        )
        .unwrap()["container"]
        .clone();
    b.call(
        "backup.restore",
        json!({"container": container, "passphrase": pass, "confirm": true}),
    )
    .unwrap();
    assert_eq!(pins(dir_b.path(), &keys.device_id), (None, None, None));
    assert!(!b.peer_is_two_way(&keys.device_id).unwrap());
    assert_eq!(
        b.open_peer_session(&keys.device_id, Some(&account_subject(ALICE)), None)
            .unwrap_err()
            .code,
        codes::DEVICE_REPAIR_REQUIRED
    );
}

/// The half of the exchange a computer the test controls would send for `device_id`.
fn answer_for(host: &HostIdentity, device_id: &str) -> Value {
    json!({
        "v": 1,
        "hostId": host.host_id(),
        "deviceId": device_id,
        "accountSubject": account_subject(ALICE),
        "jwk": {"kty": "OKP", "crv": "Ed25519", "x": b64url(&DeviceKeys::generate().signing_public())},
        "noisePublic": b64url(&DeviceKeys::generate().noise_public()),
    })
}

#[test]
fn registration_refuses_this_computers_own_keys_and_never_overwrites_another_row() {
    let dir_a = tempfile::tempdir().unwrap();
    let (a, _) = open_host(dir_a.path(), Some(ALICE));
    let bundle: HostKeyBundle =
        serde_json::from_value(a.call("saqr.host.bundle", json!({})).unwrap()).unwrap();
    let own = VerifiedHostKeys {
        signing: b64url_decode(&bundle.signing_key)
            .unwrap()
            .try_into()
            .unwrap(),
        noise: b64url_decode(&bundle.noise_key)
            .unwrap()
            .try_into()
            .unwrap(),
    };
    let keys = DeviceKeys::generate();
    let other = HostIdentity::generate();
    let refused = |host: &HostIdentity, answer: Value, remote: Option<VerifiedHostKeys>| {
        let (session, mut joined) = answer_from(host, &keys, answer);
        if let Some(remote) = remote {
            joined.remote = remote;
        }
        register(&a, &joined, &session).unwrap_err().code
    };

    // The answer's device key is this computer's own host key.
    let mut echo = answer_for(&other, &keys.device_id);
    echo["noisePublic"] = json!(bundle.noise_key);
    assert_eq!(refused(&other, echo, None), codes::PAIRING_KEY_MISMATCH);
    let mut echo = answer_for(&other, &keys.device_id);
    echo["jwk"]["x"] = json!(bundle.signing_key);
    assert_eq!(refused(&other, echo, None), codes::PAIRING_KEY_MISMATCH);
    // The "other" computer is this one: its host id, or its pinned host keys.
    let mirror = HostIdentity::from_secrets(&a.host_id().unwrap(), &[7; 32], &[8; 32]);
    let answer = answer_for(&mirror, &keys.device_id);
    assert_eq!(refused(&mirror, answer, None), codes::PAIRING_KEY_MISMATCH);
    let answer = answer_for(&other, &keys.device_id);
    assert_eq!(
        refused(&other, answer, Some(own)),
        codes::PAIRING_KEY_MISMATCH
    );
    // A grant with no generation or envelope epoch.
    let (session, joined) = answer_from_at(&other, &keys, answer_for(&other, &keys.device_id), 0);
    assert_eq!(
        register(&a, &joined, &session).unwrap_err().code,
        codes::INVALID_PARAMS
    );
    assert!(!a.peer_is_two_way(&keys.device_id).unwrap());

    // Registered once; a retry with the same answer is fine, other keys are refused.
    let answer = answer_for(&other, &keys.device_id);
    let (session, joined) = answer_from(&other, &keys, answer.clone());
    register(&a, &joined, &session).unwrap();
    let (session, joined) = answer_from(&other, &keys, answer.clone());
    register(&a, &joined, &session).unwrap();
    let mut swapped = answer.clone();
    swapped["noisePublic"] = json!(b64url(&DeviceKeys::generate().noise_public()));
    assert_eq!(refused(&other, swapped, None), codes::PAIRING_KEY_MISMATCH);
    let mut swapped = answer.clone();
    swapped["jwk"]["x"] = json!(b64url(&DeviceKeys::generate().signing_public()));
    assert_eq!(refused(&other, swapped, None), codes::PAIRING_KEY_MISMATCH);

    // Revoked here: a retried completion never brings it back.
    a.call("device.revoke", json!({"deviceId": keys.device_id}))
        .unwrap();
    assert_eq!(pins(dir_a.path(), &keys.device_id), (None, None, None));
    assert_eq!(refused(&other, answer, None), codes::ALREADY_PAIRED);
    assert!(!row(dir_a.path(), &keys.device_id).7);
    let status: String = rusqlite::Connection::open(dir_a.path().join("saqr.sqlite"))
        .unwrap()
        .query_row(
            "SELECT status FROM devices WHERE device_id = ?1",
            [&keys.device_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "revoked");

    // A phone paired here is never turned into a computer under the same id.
    let phone = DeviceKeys::generate();
    let start = a.call("device.pair.start", json!({})).unwrap();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), T0).unwrap();
    let pbundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let (m1, _) = PairingClient::new(&phone, qr, &pbundle, "Phone", "ios")
        .unwrap()
        .request(T0)
        .unwrap();
    let hs = a
        .call("remote.pair.handshake", json!({"message": b64url(&m1)}))
        .unwrap();
    a.call(
        "device.pair.approve",
        json!({"requestId": hs["requestId"], "sas": hs["sas"]}),
    )
    .unwrap();
    let (session, joined) = answer_from(&other, &phone, answer_for(&other, &phone.device_id));
    assert_eq!(
        register(&a, &joined, &session).unwrap_err().code,
        codes::ALREADY_PAIRED
    );
    let kind: String = rusqlite::Connection::open(dir_a.path().join("saqr.sqlite"))
        .unwrap()
        .query_row(
            "SELECT device_kind FROM devices WHERE device_id = ?1",
            [&phone.device_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kind, "phone");
}
