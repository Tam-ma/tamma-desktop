use super::*;

#[test]
fn a_backup_without_a_registry_cannot_restore_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    h.pair(&phone);
    let pass = random_id::<24>();
    let bad = h
        .call(
            "backup.export",
            json!({"passphrase":pass,"params":"invalid"}),
        )
        .unwrap_err();
    assert_eq!(bad.code, codes::INVALID_PARAMS);
    let exported = h.call("backup.export", json!({"passphrase":pass})).unwrap();
    assert_eq!(exported["includesRegistry"], false);
    let before = h.call("device.list", json!({})).unwrap();
    let err=h.call("backup.restore",json!({"passphrase":pass,"container":exported["container"],"confirm":true,"restoreRegistry":true})).unwrap_err();
    assert_eq!(err.code, codes::BACKUP_REGISTRY);
    assert_eq!(h.call("device.list", json!({})).unwrap(), before);
    assert!(h.session(&phone).is_ok());
}

#[test]
fn the_relay_can_deliver_an_approval_only_within_the_invitation_lifetime() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    let (qr, bundle) = h.start();
    let (id, _, sas) = h.request(&phone, &qr, &bundle);
    h.call("device.pair.approve", json!({"requestId":id,"sas":sas}))
        .unwrap();
    let approved = json!({"t":"pairing.approve","pairingHandle":b64url(&tamma_saqr::util::sha256(qr.invitation.as_bytes())),"deviceId":phone.device_id,"jkt":phone.jkt()});
    let (allowlist, intents) = h.saqr.relay_state().unwrap();
    assert_eq!(intents, vec![approved]);
    h.clock.store(qr.expires_at_ms, Ordering::SeqCst);
    let (after, intents) = h.saqr.relay_state().unwrap();
    assert_eq!(after, allowlist);
    assert!(intents.is_empty());
}

#[test]
fn expired_pending_pairings_are_removed_and_emit_one_expiry_event() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path());
    let phone = DeviceKeys::generate();
    let (qr, bundle) = h.start();
    let (id, _, _) = h.request(&phone, &qr, &bundle);
    let pending = || h.call("device.pair.pending", json!({})).unwrap()["pending"].clone();
    let before = pending();
    assert_eq!(before[0]["requestId"], id);
    assert_eq!(before[0]["deviceId"], phone.device_id);
    h.clock
        .store(before[0]["expiresAt"].as_u64().unwrap(), Ordering::SeqCst);
    assert_eq!(pending(), json!([]));
    assert_eq!(pending(), json!([]));
    let events = h.events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.event_type == "DEVICE.PAIRING.EXPIRED" && e.payload["requestId"] == id)
            .count(),
        1
    );
}

#[test]
fn closing_the_session_during_event_delivery_stops_the_update() {
    struct CloseOnDelivery {
        host: Weak<Saqr>,
        session: String,
    }
    impl CommandExecutor for CloseOnDelivery {
        fn execute(&self, _: &RemoteCommand) -> tamma_saqr::Result<Value> {
            self.host.upgrade().unwrap().close_session(&self.session);
            Ok(json!({"storeId":"store","seq":1}))
        }
    }
    let root = tempfile::tempdir().unwrap();
    let h = host(root.path());
    let device = DeviceKeys::generate();
    h.pair(&device);
    let session = h.session(&device).unwrap();
    h.saqr.set_executor(Arc::new(CloseOnDelivery {
        host: Arc::downgrade(&h.saqr),
        session: session.session_id.clone(),
    }));
    let error = h
        .saqr
        .event_update(&session.session_id, "store", 0)
        .unwrap_err();
    assert_eq!(error.code, codes::SESSION_UNKNOWN);
    assert_eq!(error.message, "session closed");
}
