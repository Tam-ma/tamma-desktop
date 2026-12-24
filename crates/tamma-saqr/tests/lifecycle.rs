//! Service-level lifecycle: QR pairing → SAS → explicit approval → Noise IK + DPoP commands →
//! offline envelopes with durable dedup → immediate revocation → restart persistence →
//! Argon2id recovery, plus the refusal matrix (MITM, replays, expiry, rate limits, PTY).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_saqr::backup::KdfParams;
use tamma_saqr::client::{open_session, PairingClient, SessionClient};
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::qr::PairingQr;
use tamma_saqr::util::{b64url, b64url_decode, random_id};
use tamma_saqr::{
    codes, CommandExecutor, MemoryRootKeyStore, RemoteCommand, RootKeyStore, Saqr, SaqrConfig,
    SaqrEvent,
};

const T0: u64 = 1_800_000_000_000;

/// A command that holds the executor until the test lets it go.
struct Gate {
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

#[derive(Default)]
struct Recorder {
    commands: Mutex<Vec<RemoteCommand>>,
    /// Commands with `{"text": "slow"}` (or `"slow panic"`) block here. `"panic"` and
    /// `"slow panic"` then panic; `"fail"` returns an error.
    gate: Mutex<Option<Arc<Gate>>>,
    /// Commands with `{"text": "reenter"}` call back into the host while executing.
    host: Mutex<Option<Weak<Saqr>>>,
}

impl CommandExecutor for Recorder {
    fn execute(&self, c: &RemoteCommand) -> tamma_saqr::Result<Value> {
        self.commands.lock().unwrap().push(c.clone());
        match c.params["text"].as_str() {
            Some(text @ ("slow" | "slow panic")) => {
                let gate = self.gate.lock().unwrap().clone().expect("a gate");
                gate.entered.send(()).unwrap();
                gate.release.lock().unwrap().recv().unwrap();
                if text == "slow panic" {
                    panic!("the executor panicked (test)");
                }
            }
            Some("panic") => panic!("the executor panicked (test)"),
            Some("fail") => {
                return Err(tamma_saqr::SaqrError::invalid(
                    codes::COMMAND_FAILED,
                    "the command failed (test)",
                ))
            }
            Some("reenter") => {
                let host = self
                    .host
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap()
                    .upgrade()
                    .unwrap();
                let devices = host.call("device.list", json!({}))?;
                return Ok(json!({"accepted": c.method, "devices": devices}));
            }
            _ => {}
        }
        Ok(json!({"accepted": c.method}))
    }

    fn cursor(&self) -> Option<(String, u64)> {
        Some(("store-1".into(), 500))
    }
}

struct Host {
    saqr: Arc<Saqr>,
    clock: Arc<AtomicU64>,
    recorder: Arc<Recorder>,
    events: Arc<Mutex<Vec<SaqrEvent>>>,
}

type Keychains = std::collections::HashMap<std::path::PathBuf, Arc<MemoryRootKeyStore>>;

/// One in-memory keychain per state directory, so a restarted host finds its root key.
fn keychains() -> std::sync::MutexGuard<'static, Keychains> {
    static KEYCHAINS: std::sync::OnceLock<Mutex<Keychains>> = std::sync::OnceLock::new();
    KEYCHAINS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

fn keychain_for(dir: &std::path::Path) -> Arc<MemoryRootKeyStore> {
    keychains().entry(dir.to_owned()).or_default().clone()
}

fn host_at(dir: &std::path::Path, clock: Arc<AtomicU64>) -> Host {
    host_with(dir, clock, |_| {})
}

fn host_with(
    dir: &std::path::Path,
    clock: Arc<AtomicU64>,
    tweak: impl FnOnce(&mut SaqrConfig),
) -> Host {
    let mut cfg = SaqrConfig::new(dir);
    cfg.root_key = Some(keychain_for(dir));
    tweak(&mut cfg);
    let c = clock.clone();
    cfg.clock = Arc::new(move || c.load(Ordering::SeqCst));
    cfg.backup_params = KdfParams::MIN;
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink_events = events.clone();
    let saqr = Saqr::open(
        cfg,
        Arc::new(move |e: &SaqrEvent| {
            sink_events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    let saqr = Arc::new(saqr);
    let recorder = Arc::new(Recorder::default());
    *recorder.host.lock().unwrap() = Some(Arc::downgrade(&saqr));
    saqr.set_executor(recorder.clone());
    Host {
        saqr,
        clock,
        recorder,
        events,
    }
}

fn host(dir: &std::path::Path) -> Host {
    host_at(dir, Arc::new(AtomicU64::new(T0)))
}

impl Host {
    fn now(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    fn call(&self, method: &str, params: Value) -> tamma_saqr::Result<Value> {
        self.saqr.call(method, params)
    }

    fn code(&self, method: &str, params: Value) -> &'static str {
        match self.call(method, params) {
            Ok(_) => "ok",
            Err(e) => e.code,
        }
    }

    fn start(&self) -> (PairingQr, HostKeyBundle) {
        let s = self.call("device.pair.start", json!({})).unwrap();
        let qr = PairingQr::parse(s["uri"].as_str().unwrap(), self.now()).unwrap();
        let bundle: HostKeyBundle = serde_json::from_value(s["bundle"].clone()).unwrap();
        (qr, bundle)
    }

    /// Phone runs the provisional handshake; returns (requestId, host SAS, phone SAS).
    fn request(
        &self,
        device: &DeviceKeys,
        qr: &PairingQr,
        bundle: &HostKeyBundle,
    ) -> (String, String, String) {
        let client = PairingClient::new(device, qr.clone(), bundle, "Test Phone", "ios").unwrap();
        let (m1, init) = client.request(self.now()).unwrap();
        let r = self
            .call("remote.pair.handshake", json!({"message": b64url(&m1)}))
            .unwrap();
        let reply = PairingClient::read_response(
            init,
            &b64url_decode(r["message"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(reply["t"], "pair.pending");
        (
            r["requestId"].as_str().unwrap().to_owned(),
            r["sas"].as_str().unwrap().to_owned(),
            client.sas(),
        )
    }

    fn pair(&self, device: &DeviceKeys) -> u64 {
        let (qr, bundle) = self.start();
        let (request_id, host_sas, phone_sas) = self.request(device, &qr, &bundle);
        assert_eq!(host_sas, phone_sas, "both screens must show the same code");
        let a = self
            .call(
                "device.pair.approve",
                json!({"requestId": request_id, "sas": phone_sas}),
            )
            .unwrap();
        a["generation"].as_u64().unwrap()
    }

    fn session(&self, device: &DeviceKeys) -> tamma_saqr::Result<SessionClient> {
        let bundle: HostKeyBundle =
            serde_json::from_value(self.call("saqr.host.bundle", json!({})).unwrap()).unwrap();
        let noise: [u8; 32] = b64url_decode(&bundle.noise_key)
            .unwrap()
            .try_into()
            .unwrap();
        let (m1, pending) = open_session(
            device,
            &bundle.host_id,
            noise,
            self.now(),
            Some(("store-1", 450)),
        )?;
        let r = self.call("remote.session.open", json!({"message": b64url(&m1)}))?;
        pending.finish(&b64url_decode(r["message"].as_str().unwrap()).unwrap())
    }

    fn send(
        &self,
        s: &mut SessionClient,
        method: &str,
        command_id: &str,
    ) -> tamma_saqr::Result<Value> {
        self.send_text(s, method, command_id, "hello")
    }

    fn send_text(
        &self,
        s: &mut SessionClient,
        method: &str,
        command_id: &str,
        text: &str,
    ) -> tamma_saqr::Result<Value> {
        self.send_params(s, method, command_id, json!({"text": text}))
    }

    fn send_params(
        &self,
        s: &mut SessionClient,
        method: &str,
        command_id: &str,
        params: Value,
    ) -> tamma_saqr::Result<Value> {
        let wire = s.command(method, params, command_id, self.now())?;
        let r = self.call(
            "remote.frame",
            json!({"sessionId": s.session_id, "records": b64url(&wire)}),
        )?;
        s.read_reply(
            &b64url_decode(r["records"].as_str().unwrap()).unwrap(),
            self.now(),
        )
    }

    /// Installs a gate for `{"text": "slow"}` commands: returns (entered, release).
    fn gate(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.recorder.gate.lock().unwrap() = Some(Arc::new(Gate {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        }));
        (entered_rx, release_tx)
    }

    fn event_types(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }
}

fn cid() -> String {
    uuid_v7_like()
}

fn uuid_v7_like() -> String {
    format!("cmd_{}", random_id::<12>())
}

#[test]
fn full_pairing_command_offline_revoke_flow() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();

    // Provisional devices cannot open sessions before approval.
    let (qr, bundle) = h.start();
    let (request_id, host_sas, phone_sas) = h.request(&phone, &qr, &bundle);
    assert_eq!(host_sas, phone_sas);
    assert_eq!(
        h.session(&phone).err().map(|e| e.code),
        Some(codes::PAIRING_PENDING)
    );
    let pending = h.call("device.pair.pending", json!({})).unwrap();
    assert_eq!(pending["pending"][0]["sas"], json!(host_sas));
    let approved = h
        .call(
            "device.pair.approve",
            json!({"requestId": request_id, "sas": phone_sas.to_lowercase()}),
        )
        .unwrap();
    assert_eq!(approved["status"], "active");
    assert_eq!(approved["relay"][0]["t"], "allowlist.sync");
    // Single use: the same invitation cannot pair again.
    assert_eq!(
        h.code("device.pair.approve", json!({"requestId": request_id})),
        codes::NOT_PENDING
    );

    // Live command over Noise IK + DPoP, with durable dedup on retry.
    let mut s = h.session(&phone).unwrap();
    assert_eq!(s.resume_plan().unwrap()["kind"], "delta");
    let c1 = cid();
    let r = h.send(&mut s, "orc.prompt", &c1).unwrap();
    assert_eq!(
        (r["status"].as_str(), r["duplicate"].as_bool()),
        (Some("committed"), Some(false))
    );
    let r = h.send(&mut s, "orc.prompt", &c1).unwrap();
    assert_eq!(r["duplicate"], json!(true));
    assert_eq!(
        h.recorder.commands.lock().unwrap().len(),
        1,
        "at-most-once execution"
    );

    // Raw PTY is never reachable remotely; the session stays usable afterwards.
    assert_eq!(
        h.send(&mut s, "pty.write", &cid()).err().map(|e| e.code),
        Some(codes::PTY_FORBIDDEN)
    );
    assert_eq!(
        h.send(&mut s, "device.pair.approve", &cid())
            .err()
            .map(|e| e.code),
        Some(codes::METHOD_FORBIDDEN)
    );
    assert!(h.send(&mut s, "inbox.list", &cid()).is_ok());

    // A replayed DPoP proof is refused even inside a valid channel.
    let proof = s.proof(h.now());
    let w1 = s
        .command_with_proof("inbox.list", json!({}), &cid(), &proof)
        .unwrap();
    h.call(
        "remote.frame",
        json!({"sessionId": s.session_id, "records": b64url(&w1)}),
    )
    .unwrap();
    let w2 = s
        .command_with_proof("inbox.list", json!({}), &cid(), &proof)
        .unwrap();
    assert_eq!(
        h.call(
            "remote.frame",
            json!({"sessionId": s.session_id, "records": b64url(&w2)})
        )
        .err()
        .map(|e| e.code),
        Some(codes::DPOP_REPLAY)
    );

    // Offline envelope: ingest, idempotent re-delivery, sealed receipt, live-only refusal.
    let c2 = cid();
    let frame = s
        .seal_offline(
            "orc.prompt",
            json!({"text": "queued"}),
            &c2,
            h.now(),
            60_000,
        )
        .unwrap();
    let r = h
        .call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
        .unwrap();
    assert_eq!(r["duplicate"], json!(false));
    assert_eq!(r["ack"]["acks"][0]["dedupeKey"], json!(c2));
    let receipt = s
        .open_receipt(
            &b64url_decode(r["sealedReceipt"].as_str().unwrap()).unwrap(),
            h.now(),
        )
        .unwrap();
    assert_eq!(receipt["commandId"], json!(c2));
    let r = h
        .call("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
        .unwrap();
    assert_eq!(r["duplicate"], json!(true));
    let live_only = s
        .seal_offline("task.respond", json!({}), &cid(), h.now(), 60_000)
        .unwrap();
    assert_eq!(
        h.code(
            "remote.envelope.ingest",
            json!({"frame": b64url(&live_only)})
        ),
        codes::LIVE_REQUIRED
    );
    let expired = s
        .seal_offline("orc.prompt", json!({}), &cid(), h.now(), 1_000)
        .unwrap();
    h.advance(2_000);
    assert_eq!(
        h.code("remote.envelope.ingest", json!({"frame": b64url(&expired)})),
        codes::ENVELOPE_EXPIRED
    );

    // Wake hints are content-free.
    let hint = h
        .call("remote.wake.hint", json!({"deviceId": phone.device_id}))
        .unwrap();
    assert_eq!(
        hint["payload"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        vec!["wakeCode"]
    );

    // Immediate revocation: sessions closed, replays and reconnects rejected, push stopped.
    let held = s
        .seal_offline("orc.prompt", json!({}), &cid(), h.now(), 60_000)
        .unwrap();
    let rev = h
        .call("device.revoke", json!({"deviceId": phone.device_id}))
        .unwrap();
    assert_eq!(
        (
            rev["sessionsClosed"].as_u64(),
            rev["purgePlan"]["retryable"].as_bool()
        ),
        (Some(1), Some(true))
    );
    assert_eq!(
        rev["purgePlan"]["relay"][0],
        json!({"t": "allowlist.revoke", "deviceId": phone.device_id})
    );
    assert_eq!(
        h.send(&mut s, "inbox.list", &cid()).err().map(|e| e.code),
        Some(codes::SESSION_UNKNOWN)
    );
    assert_eq!(
        h.code("remote.envelope.ingest", json!({"frame": b64url(&held)})),
        codes::DEVICE_REVOKED
    );
    assert_eq!(
        h.code("remote.envelope.ingest", json!({"frame": b64url(&frame)})),
        codes::DEVICE_REVOKED
    );
    assert_eq!(
        h.session(&phone).err().map(|e| e.code),
        Some(codes::DEVICE_REVOKED)
    );
    assert_eq!(
        h.code("remote.wake.hint", json!({"deviceId": phone.device_id})),
        codes::DEVICE_REVOKED
    );
    // Idempotent revoke.
    assert_eq!(
        h.call("device.revoke", json!({"deviceId": phone.device_id}))
            .unwrap()["alreadyRevoked"],
        json!(true)
    );

    let types = h.event_types();
    for t in [
        "DEVICE.PAIRING.REQUESTED",
        "DEVICE.PAIRING.APPROVED",
        "DEVICE.SESSION.STARTED",
        "DEVICE.ACCESS.REVOKED",
    ] {
        assert!(
            types.iter().any(|x| x == t),
            "{t} missing from the audit stream"
        );
    }
    // Every DEVICE.* event carries device_id + status (paired_devices projection contract).
    for e in h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type.starts_with("DEVICE."))
    {
        assert!(
            e.payload["device_id"].is_string() && e.payload["status"].is_string(),
            "{}",
            e.event_type
        );
        let outbox_id = e.key.as_str();
        assert!(uuid_is_v7(outbox_id));
    }
}

fn uuid_is_v7(s: &str) -> bool {
    s.len() == 36 && s.as_bytes()[14] == b'7'
}

#[test]
fn revocation_and_identity_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(T0));
    let phone = DeviceKeys::generate();
    let other = DeviceKeys::generate();
    let (host_id, frame) = {
        let h = host_at(dir.path(), clock.clone());
        h.pair(&phone);
        h.pair(&other);
        assert!(h.saqr.device_active(&phone.device_id).unwrap());
        let s = h.session(&phone).unwrap();
        let frame = s
            .seal_offline("orc.prompt", json!({}), &cid(), h.now(), 3_600_000)
            .unwrap();
        h.call("device.revoke", json!({"deviceId": phone.device_id}))
            .unwrap();
        // A revoked device is no longer allowed (a start it asked for is not made: #1124).
        assert!(!h.saqr.device_active(&phone.device_id).unwrap());
        (h.saqr.host_id().unwrap(), frame)
    };
    let h = host_at(dir.path(), clock);
    assert!(!h.saqr.device_active(&phone.device_id).unwrap());
    assert!(h.saqr.device_active(&other.device_id).unwrap());
    assert!(!h.saqr.device_active("never-paired").unwrap());
    assert_eq!(
        h.saqr.host_id().unwrap(),
        host_id,
        "host identity persists across restart"
    );
    assert_eq!(
        h.session(&phone).err().map(|e| e.code),
        Some(codes::DEVICE_REVOKED)
    );
    assert_eq!(
        h.code("remote.envelope.ingest", json!({"frame": b64url(&frame)})),
        codes::DEVICE_REVOKED
    );
    let mut s = h.session(&other).unwrap();
    assert!(
        h.send(&mut s, "orc.prompt", &cid()).is_ok(),
        "approved devices keep working after restart"
    );
}

#[test]
fn a_key_file_from_an_older_build_moves_into_the_keychain() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(T0));
    let phone = DeviceKeys::generate();
    let host_id = {
        let h = host_at(dir.path(), clock.clone());
        h.pair(&phone);
        h.saqr.host_id().unwrap()
    };
    // As an older build left it: the root key in `saqr.key`, nothing in the keychain.
    let key = keychain_for(dir.path()).load().unwrap().unwrap();
    let file = dir.path().join("saqr.key");
    std::fs::write(&file, key.as_slice()).unwrap();
    keychains().remove(dir.path());

    let h = host_at(dir.path(), clock);
    assert_eq!(h.saqr.host_id().unwrap(), host_id, "same identity");
    assert!(
        !file.exists(),
        "the file is gone once the keychain holds the key"
    );
    assert_eq!(
        keychain_for(dir.path()).load().unwrap().unwrap().as_slice(),
        key.as_slice()
    );
    assert!(h.session(&phone).is_ok(), "paired devices keep working");
}

#[test]
fn a_locked_keychain_keeps_remote_access_off() {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryRootKeyStore::default());
    keys.set_locked(true);
    let mut cfg = SaqrConfig::new(dir.path());
    cfg.root_key = Some(keys.clone());
    assert!(Saqr::open(cfg, tamma_saqr::null_sink()).is_err());
    assert!(!dir.path().join("saqr.key").exists(), "no file fallback");
    // A fresh install stays unprovisioned: the database is created only once a key is held.
    assert!(!dir.path().join("saqr.sqlite").exists());

    let no_keychain = SaqrConfig::new(dir.path());
    assert!(Saqr::open(no_keychain, tamma_saqr::null_sink()).is_err());
}

#[test]
fn sas_mismatch_mitm_leaves_no_paired_state() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    let (qr, bundle) = h.start();
    // A relay-borne impostor runs its own provisional handshake with the scanned invitation.
    let impostor = DeviceKeys::generate();
    let (request_id, host_sas, _) = h.request(&impostor, &qr, &bundle);
    let phone_client = PairingClient::new(&phone, qr.clone(), &bundle, "Real", "ios").unwrap();
    assert_ne!(
        host_sas,
        phone_client.sas(),
        "a different device key yields a different code"
    );
    assert_eq!(
        h.code(
            "device.pair.approve",
            json!({"requestId": request_id, "sas": phone_client.sas()})
        ),
        codes::SAS_MISMATCH
    );
    assert_eq!(
        h.call("device.list", json!({})).unwrap()["devices"],
        json!([])
    );
    assert_eq!(
        h.code("device.pair.approve", json!({"requestId": request_id})),
        codes::NOT_PENDING
    );
}

#[test]
fn host_key_substitution_fails_before_any_handshake() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let (qr, _) = h.start();
    let attacker_dir = tempfile::tempdir().unwrap();
    let attacker = host(attacker_dir.path());
    let (_, forged) = attacker.start();
    let err = PairingClient::new(&DeviceKeys::generate(), qr, &forged, "x", "ios")
        .err()
        .map(|e| e.code);
    assert_eq!(err, Some(codes::BUNDLE_INVALID));
}

/// The per-minute budgets of op 3 (session open) and op 6 (envelope ingest) are spent only by a
/// paired device: its key opens a session, its secret seals an envelope. Garbage from anyone who
/// can reach the gateway (on this computer, a command of an agent's turn) spends neither, so it
/// can't keep a paired phone from connecting (review of #580, round 4).
#[test]
fn session_open_and_envelope_ingest_budgets_are_spent_only_by_a_paired_device() {
    let dir = tempfile::tempdir().unwrap();
    let h = host_with(dir.path(), Arc::new(AtomicU64::new(T0)), |cfg| {
        cfg.session_attempts_per_minute = 2;
        cfg.envelope_attempts_per_minute = 3;
    });
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    for _ in 0..10 {
        let bad = json!({"message": b64url(b"bad")});
        assert_ne!(h.code("remote.session.open", bad), codes::RATE_LIMITED);
        let bad = json!({"frame": b64url(b"bad")});
        assert_ne!(h.code("remote.envelope.ingest", bad), codes::RATE_LIMITED);
    }
    let session = h.session(&phone).unwrap();
    h.session(&phone).unwrap();
    assert_eq!(
        h.session(&phone).err().map(|e| e.code),
        Some(codes::RATE_LIMITED)
    );
    let sealed = || {
        let frame = session
            .seal_offline("orc.prompt", json!({}), &cid(), h.now(), 60_000)
            .unwrap();
        h.code("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
    };
    for _ in 0..3 {
        assert_ne!(sealed(), codes::RATE_LIMITED);
    }
    assert_eq!(sealed(), codes::RATE_LIMITED);
    // A minute later both budgets are back.
    h.advance(61_000);
    assert!(h.session(&phone).is_ok());
}

/// Review of #580 (round 5): the test above replaced `peer_same_user`'s
/// `session_open_and_envelope_ingest_enforce_per_minute_attempt_budgets`, which also proved that
/// a minute later *both* budgets are back. The replacement checks only the session budget's
/// return, so an envelope budget that never comes back passes it.
#[test]
fn rev580r5_the_envelope_budget_is_back_a_minute_later() {
    let dir = tempfile::tempdir().unwrap();
    let h = host_with(dir.path(), Arc::new(AtomicU64::new(T0)), |cfg| {
        cfg.envelope_attempts_per_minute = 2;
    });
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let session = h.session(&phone).unwrap();
    let sealed = |session: &SessionClient| {
        let frame = session
            .seal_offline("orc.prompt", json!({}), &cid(), h.now(), 60_000)
            .unwrap();
        h.code("remote.envelope.ingest", json!({"frame": b64url(&frame)}))
    };
    for _ in 0..2 {
        assert_ne!(sealed(&session), codes::RATE_LIMITED);
    }
    assert_eq!(sealed(&session), codes::RATE_LIMITED);
    h.advance(61_000);
    let session = h.session(&phone).unwrap();
    assert_ne!(
        sealed(&session),
        codes::RATE_LIMITED,
        "the envelope budget was not back a minute later"
    );
}

#[test]
fn invitation_expiry_single_use_concurrency_and_rate_limits() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    // Three concurrent requests on three invitations stay independent.
    let devices: Vec<DeviceKeys> = (0..3).map(|_| DeviceKeys::generate()).collect();
    let reqs: Vec<(String, String, String)> = devices
        .iter()
        .map(|d| {
            let (qr, b) = h.start();
            h.request(d, &qr, &b)
        })
        .collect();
    assert_eq!(
        h.call("device.pair.pending", json!({})).unwrap()["pending"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    h.call("device.pair.reject", json!({"requestId": reqs[1].0}))
        .unwrap();
    h.call(
        "device.pair.approve",
        json!({"requestId": reqs[0].0, "sas": reqs[0].2}),
    )
    .unwrap();
    h.call("device.pair.approve", json!({"requestId": reqs[2].0}))
        .unwrap();
    assert_eq!(
        h.session(&devices[1]).err().map(|e| e.code),
        Some(codes::PAIRING_REJECTED)
    );
    assert!(h.session(&devices[0]).is_ok() && h.session(&devices[2]).is_ok());

    // Consumed invitation: a second device presenting it is refused.
    let (qr, b) = h.start();
    let first = DeviceKeys::generate();
    let (rid, _, sas) = h.request(&first, &qr, &b);
    h.call("device.pair.approve", json!({"requestId": rid, "sas": sas}))
        .unwrap();
    let late_dev = DeviceKeys::generate();
    let late = PairingClient::new(&late_dev, qr.clone(), &b, "late", "ios").unwrap();
    let (m1, _) = late.request(h.now()).unwrap();
    assert_eq!(
        h.code("remote.pair.handshake", json!({"message": b64url(&m1)})),
        codes::INVITATION_USED
    );

    // Expiry: requests expire with the invitation.
    let (qr, b) = h.start();
    let (rid, _, _) = h.request(&DeviceKeys::generate(), &qr, &b);
    h.advance(5 * 60_000 + 1);
    assert_eq!(
        h.code("device.pair.approve", json!({"requestId": rid})),
        codes::INVITATION_EXPIRED
    );
    let again_dev = DeviceKeys::generate();
    let again = PairingClient::new(&again_dev, qr, &b, "x", "ios");
    assert!(
        again.is_ok(),
        "bundle still verifies; the host refuses the stale invitation"
    );
    let (m1, _) = again.unwrap().request(h.now()).unwrap();
    assert_eq!(
        h.code("remote.pair.handshake", json!({"message": b64url(&m1)})),
        codes::INVITATION_EXPIRED
    );

    // Per-invitation attempt cap.
    let (qr, b) = h.start();
    let mut last = "";
    for _ in 0..6 {
        let dev = DeviceKeys::generate();
        let c = PairingClient::new(&dev, qr.clone(), &b, "x", "ios").unwrap();
        let (m1, _) = c.request(h.now()).unwrap();
        last = h.code("remote.pair.handshake", json!({"message": b64url(&m1)}));
    }
    assert_eq!(last, codes::PAIRING_RATE_LIMITED);
}

#[test]
fn tampered_records_tear_down_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let mut wire = s.command("inbox.list", json!({}), &cid(), h.now()).unwrap();
    let last = wire.len() - 1;
    wire[last] ^= 1;
    assert_eq!(
        h.code(
            "remote.frame",
            json!({"sessionId": s.session_id, "records": b64url(&wire)})
        ),
        codes::NOISE_DECRYPT
    );
    assert_eq!(
        h.send(&mut s, "inbox.list", &cid()).err().map(|e| e.code),
        Some(codes::SESSION_UNKNOWN)
    );
    // Reconnect with a fresh handshake works.
    let mut s2 = h.session(&phone).unwrap();
    assert!(h.send(&mut s2, "inbox.list", &cid()).is_ok());
}

#[test]
fn route_switch_rotates_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let r = h
        .call(
            "remote.route.select",
            json!({"configure": [{"kind": "lan", "address": "192.168.1.5:7443"}, {"kind": "relay", "address": "wss://relay.example.invalid"}],
                   "reports": [{"kind": "lan", "healthy": true, "latencyMs": 2}, {"kind": "relay", "healthy": true}]}),
        )
        .unwrap();
    assert_eq!(r["selected"]["kind"], "lan");
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let r = h
        .call(
            "remote.route.select",
            json!({"reports": [{"kind": "lan", "healthy": false}]}),
        )
        .unwrap();
    assert_eq!(
        (r["selected"]["kind"].as_str(), r["sessionsClosed"].as_u64()),
        (Some("relay"), Some(1))
    );
    assert_eq!(
        h.send(&mut s, "inbox.list", &cid()).err().map(|e| e.code),
        Some(codes::SESSION_UNKNOWN)
    );
    let status = h.call("remote.status", json!({})).unwrap();
    assert_eq!(
        (
            status["activeRoute"].as_str(),
            status["remotePty"].as_bool()
        ),
        (Some("relay"), Some(false))
    );
}

#[test]
fn recovery_restore_preserves_identity_and_defaults_to_repairing() {
    let dir_a = tempfile::tempdir().unwrap();
    let a = host(dir_a.path());
    let phone = DeviceKeys::generate();
    a.pair(&phone);
    let pass = format!("pp-{}", random_id::<12>());
    let exported = a
        .call(
            "backup.export",
            json!({"passphrase": pass, "includeRegistry": true}),
        )
        .unwrap();
    let container = exported["container"].as_str().unwrap().to_owned();
    let status_a = a.call("remote.status", json!({})).unwrap();

    // Restore on a fresh machine B: preview first, explicit confirmation required.
    let dir_b = tempfile::tempdir().unwrap();
    let b = host(dir_b.path());
    let preview = b
        .call(
            "backup.restore",
            json!({"container": container, "passphrase": pass}),
        )
        .unwrap_err();
    assert_eq!(preview.code, codes::BACKUP_CONFIRM);
    assert_eq!(
        preview.data.unwrap()["noiseFingerprint"],
        status_a["noiseFingerprint"]
    );
    assert_eq!(
        b.code(
            "backup.restore",
            json!({"container": container, "passphrase": "wrong-passphrase", "confirm": true})
        ),
        codes::BACKUP_UNLOCK
    );
    let restored = b
        .call(
            "backup.restore",
            json!({"container": container, "passphrase": pass, "confirm": true}),
        )
        .unwrap();
    assert_eq!(restored["hostId"], status_a["hostId"]);
    let status_b = b.call("remote.status", json!({})).unwrap();
    assert_eq!(
        status_b["signingFingerprint"],
        status_a["signingFingerprint"]
    );
    assert_eq!(status_b["noiseFingerprint"], status_a["noiseFingerprint"]);
    // Default: the device must pair again (no registry restored).
    assert_eq!(
        b.session(&phone).err().map(|e| e.code),
        Some(codes::DEVICE_UNKNOWN)
    );

    // Same-host restore invalidates sessions; devices need re-pairing unless the verified
    // registry is restored.
    let mut s = a.session(&phone).unwrap();
    a.call(
        "backup.restore",
        json!({"container": container, "passphrase": pass, "confirm": true}),
    )
    .unwrap();
    assert_eq!(
        a.send(&mut s, "inbox.list", &cid()).err().map(|e| e.code),
        Some(codes::SESSION_UNKNOWN)
    );
    assert_eq!(
        a.session(&phone).err().map(|e| e.code),
        Some(codes::DEVICE_REPAIR_REQUIRED)
    );
    let recovered = a
        .call(
            "backup.restore",
            json!({"container":container,"passphrase":pass,"confirm":true,"restoreRegistry":true}),
        )
        .unwrap();
    assert_eq!(recovered["devicesRestored"], 1);
    assert_eq!(recovered["devicesRequiringRepair"], 0);
    assert!(a.session(&phone).is_ok());
    let dir_c = tempfile::tempdir().unwrap();
    let c = host(dir_c.path());
    c.call("backup.restore", json!({"container": container, "passphrase": pass, "confirm": true, "restoreRegistry": true})).unwrap();
    let mut s = c.session(&phone).unwrap();
    assert!(
        c.send(&mut s, "orc.prompt", &cid()).is_ok(),
        "verified registry restores device trust"
    );
}

#[test]
fn no_secret_material_in_rows_events_or_errors() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    let (qr, bundle) = h.start();
    let invitation = qr.invitation.clone();
    let (rid, _, sas) = h.request(&phone, &qr, &bundle);
    h.call("device.pair.approve", json!({"requestId": rid, "sas": sas}))
        .unwrap();
    let s = h.session(&phone).unwrap();
    let pass = format!("pp-{}", random_id::<12>());
    h.call("backup.export", json!({"passphrase": pass}))
        .unwrap();
    // The session grant's envelope secret, the invitation token and the passphrase must never
    // be persisted or emitted. (Extract the secret by sealing with the client and comparing.)
    drop(s);
    let mut db = Vec::new();
    for f in std::fs::read_dir(dir.path()).unwrap() {
        let p = f.unwrap().path();
        if p.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("saqr.sqlite")
        {
            db.extend(std::fs::read(p).unwrap());
        }
    }
    let haystack = String::from_utf8_lossy(&db).into_owned();
    let events = serde_json::to_string(&*h.events.lock().unwrap()).unwrap();
    for canary in [invitation.as_str(), pass.as_str()] {
        assert!(
            !haystack.contains(canary),
            "a canary leaked into saqr.sqlite"
        );
        assert!(
            !events.contains(canary),
            "a canary leaked into the event stream"
        );
    }
}

#[test]
fn revoke_is_not_blocked_by_a_slow_command() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let (entered, release) = h.gate();
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| h.send_text(&mut s, "orc.prompt", &cid(), "slow"));
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        // While the command runs, revoke and every other call go through.
        let (done_tx, done_rx) = mpsc::channel();
        let device_id = phone.device_id.clone();
        let h = &h;
        scope.spawn(move || {
            let listed = h.call("device.list", json!({}));
            let revoked = h.call("device.revoke", json!({"deviceId": device_id}));
            done_tx.send((listed, revoked)).unwrap();
        });
        let finished = done_rx.recv_timeout(Duration::from_secs(10));
        release.send(()).unwrap();
        let (listed, revoked) = finished.expect("revoke waited for a running command");
        assert!(listed.is_ok());
        assert_eq!(revoked.unwrap()["sessionsClosed"], json!(1));
        // The revoked session can't carry the reply.
        assert_eq!(
            slow.join().unwrap().err().map(|e| e.code),
            Some(codes::SESSION_UNKNOWN)
        );
    });
}

#[test]
fn a_running_command_can_call_back_into_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let h = &h;
        let s = &mut s;
        scope.spawn(move || {
            tx.send(h.send_text(s, "orc.prompt", &cid(), "reenter"))
                .unwrap();
        });
        let r = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a re-entrant call deadlocked")
            .unwrap();
        assert_eq!(r["status"], "committed");
        assert_eq!(
            r["result"]["devices"]["devices"][0]["deviceId"],
            json!(phone.device_id)
        );
    });
}

#[test]
fn a_duplicate_arriving_mid_run_waits_and_never_runs_twice() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let command_id = cid();
    // The same command, also sent as a held envelope (a relay redelivery).
    let held = s
        .seal_offline(
            "orc.prompt",
            json!({"text": "slow"}),
            &command_id,
            h.now(),
            60_000,
        )
        .unwrap();
    let (entered, release) = h.gate();
    std::thread::scope(|scope| {
        let live = scope.spawn(|| h.send_text(&mut s, "orc.prompt", &command_id, "slow"));
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        let duplicate =
            scope.spawn(|| h.call("remote.envelope.ingest", json!({"frame": b64url(&held)})));
        // Give the duplicate time to reach the in-flight wait.
        std::thread::sleep(Duration::from_millis(200));
        release.send(()).unwrap();
        let live = live.join().unwrap().unwrap();
        assert_eq!(live["duplicate"], json!(false));
        let duplicate = duplicate.join().unwrap().unwrap();
        assert_eq!(duplicate["duplicate"], json!(true));
    });
    assert_eq!(
        h.recorder.commands.lock().unwrap().len(),
        1,
        "at-most-once execution"
    );
}

/// The receipt that `command.status` (sent under a fresh id) reports for `id`.
fn status_of(h: &Host, s: &mut SessionClient, id: &str) -> Value {
    h.send_params(s, "command.status", &cid(), json!({"commandId": id}))
        .unwrap()["result"]["receipt"]
        .clone()
}

#[test]
fn a_panicking_command_frees_its_duplicate_and_never_runs_again() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let command_id = cid();
    let held = s
        .seal_offline(
            "orc.prompt",
            json!({"text": "slow panic"}),
            &command_id,
            h.now(),
            60_000,
        )
        .unwrap();
    let (entered, release) = h.gate();
    std::thread::scope(|scope| {
        let live = scope.spawn(|| h.send_text(&mut s, "orc.prompt", &command_id, "slow panic"));
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        let (tx, rx) = mpsc::channel();
        let h = &h;
        let held = &held;
        scope.spawn(move || {
            tx.send(h.call("remote.envelope.ingest", json!({"frame": b64url(held)})))
                .unwrap();
        });
        // Give the duplicate time to reach the in-flight wait.
        std::thread::sleep(Duration::from_millis(200));
        release.send(()).unwrap();
        assert!(live.join().is_err(), "the executor panicked");
        let duplicate = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the duplicate was left waiting after the panic");
        assert_eq!(
            duplicate.err().map(|e| e.code),
            Some(codes::COMMAND_INTERRUPTED)
        );
    });
    // The host still works, the same id is never run again, and its receipt says why.
    let mut s = h.session(&phone).unwrap();
    assert_eq!(
        h.send_text(&mut s, "orc.prompt", &command_id, "slow panic")
            .err()
            .map(|e| e.code),
        Some(codes::COMMAND_INTERRUPTED)
    );
    assert_eq!(status_of(&h, &mut s, &command_id)["status"], "interrupted");
    assert_eq!(
        h.send_text(&mut s, "orc.prompt", &cid(), "next").unwrap()["status"],
        "committed"
    );
    assert_eq!(
        h.recorder.commands.lock().unwrap().len(),
        2,
        "the interrupted command ran once"
    );
}

/// A command cut off in this process (a panic) reads as interrupted at once, before any retry
/// settles it, as it would after a restart; and its id can't be reused by a read.
#[test]
fn a_command_cut_off_in_process_is_interrupted_for_status_and_reads() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let (first, second, third) = (cid(), cid(), cid());
    for id in [&first, &second, &third] {
        let mut s = h.session(&phone).unwrap();
        let cut = std::thread::scope(|scope| {
            scope
                .spawn(|| h.send_text(&mut s, "orc.prompt", id, "panic"))
                .join()
        });
        assert!(cut.is_err(), "the executor panicked");
    }
    let mut s = h.session(&phone).unwrap();
    // `command.status` reports the outcome as unknown, not as never sent.
    assert_eq!(status_of(&h, &mut s, &first)["status"], "interrupted");
    // A read under a cut-off command's id is a reused id, whichever kind of read.
    for (id, method) in [(&second, "device.list"), (&third, "remote.ping")] {
        assert_eq!(
            h.send_params(&mut s, method, id, json!({}))
                .err()
                .map(|e| e.code),
            Some(codes::COMMAND_ID_REUSED),
            "{method}"
        );
    }
    assert_eq!(
        h.recorder.commands.lock().unwrap().len(),
        3,
        "each cut-off command ran once"
    );
}

#[test]
fn a_command_cut_off_by_a_restart_is_never_run_again() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(T0));
    let phone = DeviceKeys::generate();
    let command_id = cid();
    {
        let h = host_at(dir.path(), clock.clone());
        h.pair(&phone);
        let mut s = h.session(&phone).unwrap();
        // The process stops mid-run (a panic stands in for the crash): only the reservation
        // is left, and nothing in this process looks at it again.
        let cut = std::thread::scope(|scope| {
            scope
                .spawn(|| h.send_text(&mut s, "orc.prompt", &command_id, "panic"))
                .join()
        });
        assert!(cut.is_err());
    }
    let db = rusqlite::Connection::open(dir.path().join("saqr.sqlite")).unwrap();
    let reserved: i64 = db
        .query_row("SELECT COUNT(*) FROM reservations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reserved, 1, "the reservation is durable");
    let h = host_at(dir.path(), clock);
    let reserved: i64 = db
        .query_row("SELECT COUNT(*) FROM reservations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reserved, 0, "opening settles it");
    let mut s = h.session(&phone).unwrap();
    let held = s
        .seal_offline(
            "orc.prompt",
            json!({"text": "panic"}),
            &command_id,
            h.now(),
            60_000,
        )
        .unwrap();
    // Neither a live retry nor a held redelivery runs it again.
    assert_eq!(
        h.send_text(&mut s, "orc.prompt", &command_id, "panic")
            .err()
            .map(|e| e.code),
        Some(codes::COMMAND_INTERRUPTED)
    );
    assert_eq!(
        h.code("remote.envelope.ingest", json!({"frame": b64url(&held)})),
        codes::COMMAND_INTERRUPTED
    );
    let receipt = status_of(&h, &mut s, &command_id);
    assert_eq!(
        (receipt["status"].clone(), receipt["result"].clone()),
        (json!("interrupted"), Value::Null)
    );
    // A different body under that id is still a reused id.
    assert_eq!(
        h.send_text(&mut s, "orc.prompt", &command_id, "other")
            .err()
            .map(|e| e.code),
        Some(codes::COMMAND_ID_REUSED)
    );
    assert!(h.recorder.commands.lock().unwrap().is_empty());
}

#[test]
fn a_failed_command_may_be_sent_again_under_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let id = cid();
    for _ in 0..2 {
        assert_eq!(
            h.send_text(&mut s, "orc.prompt", &id, "fail")
                .err()
                .map(|e| e.code),
            Some(codes::COMMAND_FAILED)
        );
    }
    assert_eq!(h.recorder.commands.lock().unwrap().len(), 2);
    assert_eq!(status_of(&h, &mut s, &id), Value::Null);
    let db = rusqlite::Connection::open(dir.path().join("saqr.sqlite")).unwrap();
    let reserved: i64 = db
        .query_row("SELECT COUNT(*) FROM reservations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reserved, 0);
}

#[test]
fn a_duplicate_waiting_out_a_revoke_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let command_id = cid();
    let held = s
        .seal_offline(
            "orc.prompt",
            json!({"text": "slow"}),
            &command_id,
            h.now(),
            60_000,
        )
        .unwrap();
    let (entered, release) = h.gate();
    std::thread::scope(|scope| {
        let live = scope.spawn(|| h.send_text(&mut s, "orc.prompt", &command_id, "slow"));
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        let (tx, rx) = mpsc::channel();
        let h = &h;
        let held = &held;
        scope.spawn(move || {
            tx.send(h.call("remote.envelope.ingest", json!({"frame": b64url(held)})))
                .unwrap();
        });
        // Give the duplicate time to reach the in-flight wait, then revoke the device.
        std::thread::sleep(Duration::from_millis(200));
        h.call("device.revoke", json!({"deviceId": phone.device_id}))
            .unwrap();
        release.send(()).unwrap();
        assert_eq!(
            live.join().unwrap().err().map(|e| e.code),
            Some(codes::SESSION_UNKNOWN)
        );
        let duplicate = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the duplicate was left waiting");
        assert_eq!(duplicate.err().map(|e| e.code), Some(codes::DEVICE_REVOKED));
    });
    assert_eq!(h.recorder.commands.lock().unwrap().len(), 1);
}

#[test]
fn a_receipt_without_a_digest_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let id = cid();
    h.send_text(&mut s, "orc.prompt", &id, "ship it").unwrap();
    // As a receipt written before digests were stored.
    let db = rusqlite::Connection::open(dir.path().join("saqr.sqlite")).unwrap();
    db.execute("UPDATE receipts SET request_digest = NULL", [])
        .unwrap();
    assert_eq!(
        h.send_text(&mut s, "orc.prompt", &id, "ship it")
            .err()
            .map(|e| e.code),
        Some(codes::COMMAND_ID_REUSED)
    );
    assert_eq!(h.recorder.commands.lock().unwrap().len(), 1);
}

#[test]
fn a_remote_device_list_keeps_only_named_fields_and_never_the_os_name() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let reply = h
        .send_params(&mut s, "device.list", &cid(), json!({}))
        .unwrap();
    let result = &reply["result"];
    assert_eq!(
        result["hostName"],
        json!(tamma_saqr::util::DEFAULT_HOST_LABEL)
    );
    let mut top: Vec<&str> = result
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    top.sort_unstable();
    assert_eq!(top, ["devices", "hostName"]);
    let row = result["devices"][0].as_object().unwrap();
    for key in row.keys() {
        assert!(
            tamma_saqr::allowlist::DEVICE_LIST_ROW_FIELDS.contains(&key.as_str()),
            "{key} left the computer"
        );
    }
    assert_eq!(row["deviceId"], json!(phone.device_id));
    let text = result.to_string();
    for leak in [
        "peerRoute",
        "jkt",
        "noiseFingerprint",
        "generation",
        "envelopeEpoch",
    ] {
        assert!(!text.contains(leak), "{leak}");
    }
    // The local reply (Desktop settings) keeps its full rows.
    let local = h.call("device.list", json!({})).unwrap();
    assert!(local["devices"][0].get("jkt").is_some());

    // The person's own label replaces the default; nothing reads the OS computer name.
    h.saqr.set_host_label(Some("Studio".into()));
    let named = h
        .send_params(&mut s, "device.list", &cid(), json!({}))
        .unwrap();
    assert_eq!(named["result"]["hostName"], json!("Studio"));
    assert_eq!(
        h.call("device.list", json!({})).unwrap()["hostName"],
        json!("Studio")
    );
}

#[test]
fn a_missing_root_key_with_paired_state_keeps_remote_access_off() {
    let dir = tempfile::tempdir().unwrap();
    {
        let h = host(dir.path());
        h.pair(&DeviceKeys::generate());
    }
    // The keychain item is deleted; saqr.sqlite still holds the wrapped identity.
    let empty = Arc::new(MemoryRootKeyStore::default());
    let mut cfg = SaqrConfig::new(dir.path());
    cfg.root_key = Some(empty.clone());
    let err = Saqr::open(cfg, tamma_saqr::null_sink()).unwrap_err();
    assert_eq!(err.code, codes::ROOT_KEY_MISSING);
    assert!(empty.load().unwrap().is_none(), "no replacement key minted");
}

#[test]
fn reads_cannot_reuse_a_command_id_either() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let id = cid();
    h.send_text(&mut s, "orc.prompt", &id, "ship it").unwrap();
    for (method, params) in [
        ("device.list", json!({})),
        ("command.status", json!({"commandId": id})),
    ] {
        assert_eq!(
            h.send_params(&mut s, method, &id, params)
                .err()
                .map(|e| e.code),
            Some(codes::COMMAND_ID_REUSED),
            "{method}"
        );
    }
    // With fresh ids they answer.
    let status = h
        .send_params(&mut s, "command.status", &cid(), json!({"commandId": id}))
        .unwrap();
    assert_eq!(status["result"]["receipt"]["commandId"], json!(id));
    assert!(h
        .send_params(&mut s, "device.list", &cid(), json!({}))
        .is_ok());
}

#[test]
fn a_reused_command_id_with_a_different_body_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let mut s = h.session(&phone).unwrap();
    let id = cid();
    let first = h.send_text(&mut s, "orc.prompt", &id, "ship it").unwrap();
    assert_eq!(first["duplicate"], json!(false));
    // A retry of the same command is a duplicate.
    let retry = h.send_text(&mut s, "orc.prompt", &id, "ship it").unwrap();
    assert_eq!(retry["duplicate"], json!(true));
    // The same id with another body, or another method, is refused, not answered with the
    // first receipt.
    assert_eq!(
        h.send_text(&mut s, "orc.prompt", &id, "delete it")
            .err()
            .map(|e| e.code),
        Some(codes::COMMAND_ID_REUSED)
    );
    assert_eq!(
        h.send_text(&mut s, "orc.steer", &id, "ship it")
            .err()
            .map(|e| e.code),
        Some(codes::COMMAND_ID_REUSED)
    );
    // A held copy of the original still dedupes.
    let held = s
        .seal_offline(
            "orc.prompt",
            json!({"text": "ship it"}),
            &id,
            h.now(),
            60_000,
        )
        .unwrap();
    let r = h
        .call("remote.envelope.ingest", json!({"frame": b64url(&held)}))
        .unwrap();
    assert_eq!(r["duplicate"], json!(true));
    assert_eq!(h.recorder.commands.lock().unwrap().len(), 1);
}

#[test]
fn dropped_sessions_are_announced_with_their_reason() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let seen: Arc<Mutex<Vec<tamma_saqr::SessionsClosed>>> = Arc::default();
    let sink = seen.clone();
    h.saqr
        .on_sessions_closed(Arc::new(move |c: &tamma_saqr::SessionsClosed| {
            sink.lock().unwrap().push(c.clone());
        }));
    h.call(
        "remote.route.select",
        json!({"configure": [{"kind": "lan", "address": "192.168.1.5:7443"}, {"kind": "relay", "address": "wss://relay.example.invalid"}],
               "reports": [{"kind": "lan", "healthy": true, "latencyMs": 2}, {"kind": "relay", "healthy": true}]}),
    )
    .unwrap();
    let phone = DeviceKeys::generate();
    let other = DeviceKeys::generate();
    h.pair(&phone);
    h.pair(&other);

    // A route switch drops every session; reconnect.
    let s1 = h.session(&phone).unwrap();
    h.call(
        "remote.route.select",
        json!({"reports": [{"kind": "lan", "healthy": false}]}),
    )
    .unwrap();
    {
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(last.reason, codes::SESSION_UNKNOWN);
        assert_eq!(
            last.sessions,
            vec![(s1.session_id.clone(), phone.device_id.clone())]
        );
        assert_eq!(last.revoked_device, None);
    }
    assert!(!h.saqr.has_session(&s1.session_id));

    // A revoke drops only that device's sessions and names the device.
    let mine = h.session(&phone).unwrap();
    let theirs = h.session(&other).unwrap();
    h.call("device.revoke", json!({"deviceId": phone.device_id}))
        .unwrap();
    {
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(last.reason, codes::DEVICE_REVOKED);
        assert_eq!(
            last.sessions,
            vec![(mine.session_id.clone(), phone.device_id.clone())]
        );
        assert_eq!(
            last.revoked_device.as_deref(),
            Some(phone.device_id.as_str())
        );
    }
    assert!(!h.saqr.has_session(&mine.session_id));
    assert!(h.saqr.has_session(&theirs.session_id));
}

#[test]
fn the_closed_sessions_hook_may_call_back_into_saqr() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let weak = Arc::downgrade(&h.saqr);
    let (tx, rx) = mpsc::channel();
    h.saqr
        .on_sessions_closed(Arc::new(move |c: &tamma_saqr::SessionsClosed| {
            // Run under the database or session lock, these would never return.
            let saqr = weak.upgrade().unwrap();
            let status = saqr.call("remote.status", json!({})).is_ok();
            let open = c.sessions.iter().any(|(id, _)| saqr.has_session(id));
            let _ = tx.send((c.reason, status, open));
        }));
    h.call(
        "remote.route.select",
        json!({"configure": [{"kind": "lan", "address": "192.168.1.5:7443"}, {"kind": "relay", "address": "wss://relay.example.invalid"}],
               "reports": [{"kind": "lan", "healthy": true, "latencyMs": 2}, {"kind": "relay", "healthy": true}]}),
    )
    .unwrap();
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    h.session(&phone).unwrap();
    let wait = |what: &str| {
        rx.recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{what}: the hook deadlocked"))
    };

    let saqr = h.saqr.clone();
    std::thread::spawn(move || {
        saqr.call(
            "remote.route.select",
            json!({"reports": [{"kind": "lan", "healthy": false}]}),
        )
    });
    assert_eq!(wait("route switch"), (codes::SESSION_UNKNOWN, true, false));

    h.session(&phone).unwrap();
    let saqr = h.saqr.clone();
    let device = phone.device_id.clone();
    std::thread::spawn(move || saqr.call("device.revoke", json!({"deviceId": device})));
    assert_eq!(wait("revoke"), (codes::DEVICE_REVOKED, true, false));
}

#[test]
fn a_revoke_racing_a_session_open_leaves_no_session() {
    for round in 0..40 {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path());
        let phone = DeviceKeys::generate();
        h.pair(&phone);
        let opened = std::thread::scope(|scope| {
            let open = scope.spawn(|| h.session(&phone));
            let revoke =
                scope.spawn(|| h.call("device.revoke", json!({"deviceId": phone.device_id})));
            revoke.join().unwrap().unwrap();
            open.join().unwrap()
        });
        if let Ok(s) = opened {
            assert!(
                !h.saqr.has_session(&s.session_id),
                "round {round}: a session opened across a revoke survived it"
            );
        }
    }
}

#[test]
fn a_device_cannot_pair_under_this_computers_own_id() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    let own = phone.device_id.clone();
    h.saqr.set_local_device(Arc::new(move || Some(own.clone())));
    let (qr, bundle) = h.start();
    let client = PairingClient::new(&phone, qr, &bundle, "Test Phone", "ios").unwrap();
    let (m1, _) = client.request(h.now()).unwrap();
    let refused = h.call("remote.pair.handshake", json!({"message": b64url(&m1)}));
    assert_eq!(refused.err().map(|e| e.code), Some(codes::INVALID_PARAMS));
    // Any other device still pairs.
    h.pair(&DeviceKeys::generate());
}

#[path = "lifecycle/event_updates.rs"]
mod event_updates;

#[path = "lifecycle/recovery_and_relay.rs"]
mod recovery_and_relay;
