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
