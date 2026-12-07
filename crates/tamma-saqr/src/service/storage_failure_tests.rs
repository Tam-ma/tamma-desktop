use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[test]
fn damaged_or_unavailable_store_errors_reach_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-directory");
    std::fs::write(&file, "").unwrap();
    let error = Saqr::open(test_config(file), null_sink()).unwrap_err();
    assert_eq!(error.code, codes::STORE);
    assert!(error.to_string().starts_with(codes::STORE));
    let err = SaqrError::from(rusqlite::Error::QueryReturnedNoRows);
    assert_eq!(err.code, codes::STORE);
    assert!(err.to_string().contains(&err.message));
}

#[test]
fn a_damaged_or_unreadable_root_key_fails_the_open_and_mints_no_key() {
    use crate::root_key::{MemoryRootKeyStore, RootKeyStore};

    // A truncated key file left by an older build is refused, not replaced, and kept.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("saqr.key"), b"truncated").unwrap();
    let keys = Arc::new(MemoryRootKeyStore::default());
    let mut cfg = SaqrConfig::new(dir.path());
    cfg.root_key = Some(keys.clone());
    let error = Saqr::open(cfg.clone(), null_sink()).unwrap_err();
    assert_eq!(error.message, "the Saqr root key has the wrong length");
    assert_eq!(
        std::fs::read(dir.path().join("saqr.key")).unwrap(),
        b"truncated"
    );
    assert!(keys.load().unwrap().is_none());

    // A truncated key in the keychain is refused too.
    std::fs::remove_file(dir.path().join("saqr.key")).unwrap();
    keys.save(b"truncated").unwrap();
    let error = Saqr::open(cfg.clone(), null_sink()).unwrap_err();
    assert_eq!(error.message, "the Saqr root key has the wrong length");
    assert_eq!(keys.load().unwrap().unwrap().as_slice(), b"truncated");

    // A locked keychain fails the open; no key is minted and nothing is written in its place.
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryRootKeyStore::default());
    keys.set_locked(true);
    let mut cfg = SaqrConfig::new(dir.path());
    cfg.root_key = Some(keys.clone());
    assert_eq!(
        Saqr::open(cfg, null_sink()).unwrap_err().message,
        "the keychain is locked"
    );
    keys.set_locked(false);
    assert!(keys.load().unwrap().is_none());
    assert!(!dir.path().join("saqr.key").exists());

    // No root-key store at all: the open is refused rather than falling back to a file.
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        Saqr::open(SaqrConfig::new(dir.path()), null_sink())
            .unwrap_err()
            .message,
        "no keychain for the Saqr root key"
    );
    assert!(!dir.path().join("saqr.key").exists());
}

#[test]
fn poisoned_runtime_stores_surface_as_internal_errors() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    assert!(format!("{cfg:?}").contains("pairing_ttl_ms"));
    let h = Saqr::open(cfg, null_sink()).unwrap();
    assert_eq!(
        format!("{h:?}"),
        format!("Saqr {{ dir: {:?}, .. }}", dir.path())
    );
    assert_eq!(format!("{:?}", h.root), "RootKey(<redacted>)");
    macro_rules! poison {
        ($guard:expr) => {
            assert!(catch_unwind(AssertUnwindSafe(|| {
                let _guard = $guard.unwrap();
                panic!("fixture");
            }))
            .is_err())
        };
    }
    poison!(h.executor.write());
    assert_eq!(
        h.event_update("session", "store", 0).unwrap_err(),
        poisoned()
    );
    poison!(h.identity.write());
    assert_eq!(h.host_id().unwrap_err(), poisoned());
    assert_eq!(
        h.call("backup.export", json!({"passphrase":"fixture-passphrase"}))
            .unwrap_err(),
        poisoned()
    );
    poison!(h.mem.lock());
    assert_eq!(h.call("remote.status", json!({})).unwrap_err(), poisoned());
    poison!(h.conn.lock());
    assert_eq!(h.relay_state().unwrap_err(), poisoned());
}

#[test]
fn malformed_rpc_arguments_have_field_specific_errors() {
    let dir = tempfile::tempdir().unwrap();
    let host = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    for (method, args, code, message) in [
        (
            "remote.route.select",
            json!({"configure":[{"kind":4}]}),
            codes::INVALID_PARAMS,
            "kind",
        ),
        (
            "remote.route.select",
            json!({"pin":"unknown"}),
            codes::ROUTE_UNKNOWN,
            "route",
        ),
        (
            "backup.restore",
            json!({"container":"!"}),
            codes::INVALID_PARAMS,
            "base64url",
        ),
    ] {
        let err = host.call(method, args).unwrap_err();
        assert_eq!(err.code, code);
        assert!(err.message.contains(message), "{err}");
    }
}

#[test]
fn missing_devices_and_damaged_envelope_storage_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let h = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    for err in [
        h.revoke("absent").unwrap_err(),
        h.wake_hint("absent").unwrap_err(),
    ] {
        assert_eq!(err.code, codes::DEVICE_UNKNOWN);
        assert_eq!(err.kind, crate::ErrorKind::NotFound);
    }
    let cmd = RemoteCommand {
        device_id: "absent".into(),
        device_label: "fixture".into(),
        command_id: "fixture".into(),
        method: "command.status".into(),
        params: json!({}),
        origin: Origin::Live,
        generation: 1,
    };
    let err = h.commit(&cmd, 0).unwrap_err();
    assert_eq!(err.code, codes::DEVICE_UNKNOWN);
    let db = h.db().unwrap();
    let missing = h.envelope_secret(&db, "missing", 2, 0).unwrap_err();
    assert!(missing.message.contains("epoch"));
    let stored = h.root.wrap("fixture", b"payload").unwrap();
    assert!(h.root.unwrap("other", &stored).is_err());
}

#[test]
fn a_stored_envelope_with_an_invalid_key_length_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let h = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    let db = h.db().unwrap();
    let wrapped = h.root.wrap(&ctx_envelope("fixture", 1), b"short").unwrap();
    db.execute("INSERT INTO envelope_keys(device_id,epoch,wrapped_secret,created_at) VALUES ('fixture',1,?1,0)",[wrapped]).unwrap();
    let err = h.envelope_secret(&db, "fixture", 1, 1).unwrap_err();
    assert_eq!(err.message, "envelope secret has the wrong length");
}

#[test]
fn status_returns_the_persisted_receipt_and_execution_failures_release_claims() {
    let dir = tempfile::tempdir().unwrap();
    let h = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    let db = h.db().unwrap();
    db.execute("INSERT INTO devices(device_id,label,platform,jkt,signing_public,noise_public,generation,status,approved_at,envelope_epoch) VALUES ('fixture','phone','ios','fixture','fixture','fixture',1,'active',0,1)",[]).unwrap();
    let wrapped = h.root.wrap(&ctx_peer_relay("fixture"), b"short").unwrap();
    db.execute(
        "UPDATE devices SET device_kind='desktop',peer_relay_key=?1 WHERE device_id='fixture'",
        [wrapped],
    )
    .unwrap();
    drop(db);
    assert_eq!(
        h.peer_relay_auth("fixture", "https://fixture.invalid/")
            .unwrap_err()
            .message,
        "peer relay key has the wrong length"
    );
    let db = h.db().unwrap();
    db.execute(
        "UPDATE devices SET device_kind='phone' WHERE device_id='fixture'",
        [],
    )
    .unwrap();
    let original = json!({"commandId":"old","result":{"accepted":true}});
    db.execute("INSERT INTO receipts(device_id,command_id,generation,receipt,created_at) VALUES ('fixture','old',1,?1,0)",[original.to_string()]).unwrap();
    drop(db);
    let mut cmd = RemoteCommand {
        device_id: "fixture".into(),
        device_label: "phone".into(),
        command_id: "current".into(),
        method: "command.status".into(),
        params: json!({"commandId":"old"}),
        origin: Origin::Live,
        generation: 1,
    };
    assert_eq!(h.commit(&cmd, 1).unwrap()["result"]["receipt"], original);
    h.db()
        .unwrap()
        .execute(
            "UPDATE receipts SET receipt='unreadable' WHERE command_id='old'",
            [],
        )
        .unwrap();
    assert_eq!(
        h.commit(&cmd, 1).unwrap_err().message,
        "invalid stored receipt"
    );
    cmd.method = "orc.prompt".into();
    let err = h.commit(&cmd, 1).unwrap_err();
    assert!(err.message.contains("no command executor"));
    assert!(h.in_flight.lock().unwrap().is_empty());
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = h.executor.write().unwrap();
        panic!("fixture");
    }))
    .is_err());
    assert_eq!(h.commit(&cmd, 1).unwrap_err(), poisoned());
    assert!(h.in_flight.lock().unwrap().is_empty());
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = h.in_flight.lock().unwrap();
        panic!("fixture");
    }))
    .is_err());
    assert_eq!(h.commit(&cmd, 1).unwrap_err(), poisoned());
}

#[test]
fn empty_session_and_pairing_messages_are_rejected_before_device_registration() {
    let dir = tempfile::tempdir().unwrap();
    let h = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    let device = crate::keys::DeviceKeys::generate();
    let host_id = h.host_id().unwrap();
    let host_key = h.with_identity(HostIdentity::noise_public).unwrap();
    let message = |payload: &[u8]| {
        let mut init =
            crate::noise::Initiator::new(device.noise_secret(), host_key, &prologue(&host_id));
        init.write_message1(payload).unwrap()
    };
    let pair = h.pair_handshake(&message(b"")).unwrap_err();
    assert_eq!(pair.message, "pairing request is not JSON");
    let args = json!({"t":"pair.request","invitation":"x".repeat(24),"deviceId":device.device_id,"nonce":"0123456789","noiseFingerprint":"fixture","label":"Fixture","platform":"ios"});
    assert!(h
        .pair_handshake(&message(args.to_string().as_bytes()))
        .unwrap_err()
        .message
        .contains("Ed25519"));
    let session = h.session_open(&message(b"")).unwrap_err();
    assert_eq!(session.message, "session request is not JSON");
    assert_eq!(
        h.call("device.pair.pending", json!({})).unwrap()["pending"],
        json!([])
    );
}

fn register_fixture(h: &Saqr, device: &crate::keys::DeviceKeys) {
    let key = device.signing_public();
    let conn = h.db().unwrap();
    conn.execute("INSERT INTO devices(device_id,label,platform,jkt,signing_public,noise_public,generation,status,approved_at,envelope_epoch) VALUES (?1,'fixture','ios',?2,?3,?4,1,'active',0,1)",params![device.device_id,jwk_thumbprint(&key),b64url(&key),b64url(&device.noise_public())]).unwrap();
    let secret = h
        .root
        .wrap(&ctx_envelope(&device.device_id, 1), &[3; 32])
        .unwrap();
    conn.execute(
        "INSERT INTO envelope_keys(device_id,epoch,wrapped_secret,created_at) VALUES (?1,1,?2,0)",
        params![device.device_id, secret],
    )
    .unwrap();
}

#[test]
fn ingest_reports_which_required_envelope_field_is_missing() {
    use crate::envelope::{FrameHeader, FrameType};
    let dir = tempfile::tempdir().unwrap();
    let h = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    let device = crate::keys::DeviceKeys::generate();
    let host_id = h.host_id().unwrap();
    let expires = h.now() + 10000;
    let mut header = FrameHeader {
        v: 1,
        host_id: host_id.clone(),
        device_id: device.device_id.clone(),
        frame_type: FrameType::Command,
        holdable: false,
        command_id: Some("fixture-command".into()),
        dedupe_key: None,
    };
    let pack = |header: &FrameHeader, purpose, bytes: &[u8]| {
        sealed::seal(&[3; 32], header, purpose, 1, expires, bytes).unwrap()
    };
    let ingest = |header: &FrameHeader, bytes: &[u8]| {
        h.envelope_ingest(&pack(header, Purpose::PhoneToHost, bytes))
            .unwrap_err()
    };
    assert_eq!(
        ingest(&header, b"").message,
        "offline envelopes must be holdable commands"
    );
    header.holdable = true;
    assert_eq!(ingest(&header, b"").code, codes::DEVICE_UNKNOWN);
    register_fixture(&h, &device);
    assert_eq!(ingest(&header, b"").message, "envelope body is not JSON");
    let partial = json!({"hostId":host_id,"deviceId":device.device_id,"commandId":header.command_id,"expiresAt":expires});
    assert_eq!(
        ingest(&header, partial.to_string().as_bytes()).message,
        "the envelope lacks an expected generation"
    );
    let conn = h.db().unwrap();
    conn.execute("UPDATE devices SET device_kind='desktop',remote_host_id=?1,account_subject='fixture-owner'",[&host_id]).unwrap();
    drop(conn);
    header.holdable = false;
    header.frame_type = FrameType::Response;
    let receipt = pack(&header, Purpose::DesktopPeer, b"");
    assert_eq!(
        h.open_peer_receipt(
            &device.device_id,
            Some("fixture-owner"),
            "fixture-command",
            &receipt
        )
        .unwrap_err()
        .message,
        "peer receipt body is not JSON"
    );
}

#[test]
fn a_session_can_only_open_while_its_device_and_executor_are_available() {
    use crate::{client::open_session, keys::DeviceKeys};
    struct RemoveDevice(std::path::PathBuf);
    impl CommandExecutor for RemoveDevice {
        fn execute(&self, _: &RemoteCommand) -> Result<Value> {
            Ok(Value::Null)
        }
        fn cursor(&self) -> Option<(String, u64)> {
            let c = Connection::open(&self.0).unwrap();
            c.execute("DELETE FROM devices", []).unwrap();
            None
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let h = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    let dev = DeviceKeys::generate();
    let request = || {
        open_session(
            &dev,
            &h.host_id().unwrap(),
            h.with_identity(HostIdentity::noise_public).unwrap(),
            h.now(),
            None,
        )
        .unwrap()
        .0
    };
    register_fixture(&h, &dev);
    h.set_executor(Arc::new(RemoveDevice(dir.path().join("saqr.sqlite"))));
    assert_eq!(
        h.session_open(&request()).unwrap_err().code,
        codes::DEVICE_UNKNOWN
    );
    h.db()
        .unwrap()
        .execute("DELETE FROM envelope_keys", [])
        .unwrap();
    register_fixture(&h, &dev);
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _g = h.executor.write().unwrap();
        panic!("fixture");
    }))
    .is_err());
    assert_eq!(h.session_open(&request()).unwrap_err(), poisoned());
    assert!(h.mem().unwrap().sessions.is_empty());
}

fn restore_with_unavailable_identity(h: &Saqr) -> SaqrError {
    let pass = crate::util::random_id::<16>();
    let container = backup::export(
        &HostIdentity::generate(),
        None,
        &pass,
        backup::KdfParams::MIN,
        0,
    )
    .unwrap();
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _g = h.identity.write().unwrap();
        panic!("fixture");
    }))
    .is_err());
    h.backup_restore(&json!({"passphrase":pass,"container":b64url(&container),"confirm":true}))
        .unwrap_err()
}

#[test]
fn an_unavailable_identity_lock_reports_an_error_to_the_restore_caller() {
    let dir = tempfile::tempdir().unwrap();
    let h = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
    assert_eq!(restore_with_unavailable_identity(&h), poisoned());
}

#[test]
fn a_failed_identity_restore_preserves_the_identity_read_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = test_config(dir.path());
    let h = Saqr::open(cfg.clone(), null_sink()).unwrap();
    let original = h.host_id().unwrap();
    assert_eq!(restore_with_unavailable_identity(&h), poisoned());
    drop(h);
    let reopened = Saqr::open(cfg, null_sink()).unwrap();
    assert_eq!(reopened.host_id().unwrap(), original);
}
