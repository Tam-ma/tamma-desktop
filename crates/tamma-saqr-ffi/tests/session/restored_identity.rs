use super::*;

#[test]
fn generated_device_restores_the_identity_used_in_pairing() {
    let keys = SaqrDeviceKeys::generate();
    let restored = SaqrDeviceKeys::restore(keys.export_for_keystore()).unwrap();
    assert_eq!(restored.device_id(), keys.device_id());
    assert_eq!(restored.signing_public(), keys.signing_public());
    assert_eq!(restored.noise_public(), keys.noise_public());
    let host = host();
    let uri = qr(&host);
    let session = SaqrPairingSession::new(
        restored,
        uri.clone(),
        host.bundle().into(),
        "fixture".into(),
        "ios".into(),
        NOW,
    )
    .unwrap();
    assert_eq!(encode_pairing_qr(session.invite()), uri);
    assert_eq!(session.transcript().device_jkt, keys.jkt());
}

#[test]
fn bridge_debug_output_only_identifies_the_session_and_device() {
    let host = host();
    let keys = device();
    let id = keys.device_id();
    assert_eq!(
        format!("{keys:?}"),
        format!("SaqrDeviceKeys {{ device_id: {id:?}, .. }}")
    );
    let material = keys.export_for_keystore();
    assert_eq!(
        format!("{material:?}"),
        format!("SaqrSecretMaterial {{ device_id: {id:?}, .. }}")
    );
    let pairing = SaqrPairingSession::new(
        keys.clone(),
        qr(&host),
        host.bundle().into(),
        "fixture".into(),
        "ios".into(),
        NOW,
    )
    .unwrap();
    assert_eq!(
        format!("{pairing:?}"),
        format!(
            "SaqrPairingSession {{ host_id: {:?}, device_id: {id:?}, .. }}",
            host.host_id()
        )
    );
    let session = SaqrNoiseSession::open(
        keys.clone(),
        host.host_id().into(),
        host.noise_public().to_vec(),
        NOW,
        None,
    )
    .unwrap();
    assert_eq!(
        format!("{session:?}"),
        format!(
            "SaqrNoiseSession {{ host_id: {:?}, open: false, .. }}",
            host.host_id()
        )
    );
    for len in [0, 31, 33] {
        assert_eq!(
            SaqrNoiseSession::open(keys.clone(), host.host_id().into(), vec![0; len], NOW, None)
                .unwrap_err()
                .code(),
            "FFI.KEY_LENGTH"
        );
    }
}

#[test]
fn unreadable_pairing_reply_consumes_the_pending_exchange() {
    let host = host();
    let session = SaqrPairingSession::new(
        device(),
        qr(&host),
        host.bundle().into(),
        "fixture".into(),
        "ios".into(),
        NOW,
    )
    .unwrap();
    let request = session.request_message(NOW).unwrap();
    let mut responder = Responder::new(host.noise_secret(), &prologue(host.host_id()));
    responder.read_message1(&request).unwrap();
    let (reply, _) = responder.write_message2(b"not JSON").unwrap();
    assert_eq!(
        session.read_response(reply.clone()).unwrap_err().code(),
        tamma_saqr::codes::FRAME_MALFORMED
    );
    assert_eq!(
        session.read_response(reply).unwrap_err().code(),
        "SESSION.STATE"
    );
}
