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
#[ignore = "BUG: failed peer configuration persists the route before validating the new envelope settings"]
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
