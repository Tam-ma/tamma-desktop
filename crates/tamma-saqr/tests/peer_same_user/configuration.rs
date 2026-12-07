use super::*;

#[test]
fn configured_peer_route_and_epoch_are_used_to_seal_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = open_host(dir.path(), Some("fixture"));
    let peer = DeviceKeys::generate();
    pair_desktop(&host, &peer, "fixture", &host.host_id().unwrap(), "fixture").unwrap();
    let secret = tamma_saqr::util::random_bytes::<32>();
    let route = "ws://127.0.0.1:9/saqr";
    host.call("device.peer.configure",json!({"deviceId":peer.device_id,"peerRoute":route,"envelopeEpoch":7,"envelopeSecret":b64url(&secret)})).unwrap();
    drop(host);
    let (host, _) = open_host(dir.path(), Some("fixture"));
    let id = uuid::Uuid::now_v7().to_string();
    let (device, frame) = host
        .seal_peer_frame(
            &peer.device_id,
            Some(&account_subject("fixture")),
            &id,
            "peer.message.deliver",
            json!({"text":"hello"}),
            T0 + 60000,
        )
        .unwrap();
    assert_eq!(device.peer_route.as_deref(), Some(route));
    let parsed = tamma_saqr::sealed::parse(&frame).unwrap();
    assert_eq!(parsed.epoch, 7);
    let body: Value = serde_json::from_slice(&parsed.open(&secret, T0).unwrap()).unwrap();
    assert_eq!(body["commandId"], id);
    assert_eq!(body["params"]["text"], "hello");
}

#[test]
fn rejected_peer_configuration_keeps_previous_route() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = open_host(dir.path(), Some("fixture"));
    let peer = DeviceKeys::generate();
    pair_desktop(&host, &peer, "fixture", &host.host_id().unwrap(), "fixture").unwrap();
    let read = || {
        host.verify_same_user_peer(&peer.device_id, Some(&account_subject("fixture")))
            .unwrap()
            .peer_route
    };
    let before = read();
    assert!(host.call("device.peer.configure",json!({"deviceId":peer.device_id,"peerRoute":"ws://127.0.0.1:9/saqr","envelopeSecret":"invalid"})).is_err());
    assert_eq!(read(), before);
}

#[test]
fn direct_peer_setters_update_the_route_and_epoch_used_by_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = open_host(dir.path(), Some("fixture"));
    let peer = DeviceKeys::generate();
    let secret = tamma_saqr::util::random_bytes::<32>();
    for err in [
        host.set_peer_route(&peer.device_id, None).unwrap_err(),
        host.store_peer_envelope_secret(&peer.device_id, 4, &secret)
            .unwrap_err(),
    ] {
        assert_eq!(err.code, "DEVICE.UNKNOWN");
    }
    pair_desktop(&host, &peer, "fixture", &host.host_id().unwrap(), "fixture").unwrap();
    let route = "wss://fixture.invalid/peer";
    host.set_peer_route(&peer.device_id, Some(route)).unwrap();
    host.store_peer_envelope_secret(&peer.device_id, 4, &secret)
        .unwrap();
    let owner = account_subject("fixture");
    let id = uuid::Uuid::now_v7().to_string();
    let (target, wire) = host
        .seal_peer_frame(
            &peer.device_id,
            Some(&owner),
            &id,
            "peer.message.deliver",
            json!({"text":"test"}),
            T0 + 60000,
        )
        .unwrap();
    assert_eq!(target.peer_route.as_deref(), Some(route));
    let message = tamma_saqr::sealed::parse(&wire).unwrap();
    assert_eq!(message.epoch, 4);
    let body: Value = serde_json::from_slice(&message.open(&secret, T0).unwrap()).unwrap();
    assert_eq!(body["commandId"], id);
    host.set_peer_route(&peer.device_id, None).unwrap();
    assert!(host
        .verify_same_user_peer(&peer.device_id, Some(&owner))
        .unwrap()
        .peer_route
        .is_none());
}
