#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use tamma_saqr::{
    qr::{percent_decode, percent_encode},
    routes::{RouteKind, RouteManager},
};

#[test]
fn every_qr_hint_selects_its_route_and_removal_fences_late_replies() {
    for route in RouteKind::ALL {
        let code = match route {
            RouteKind::Lan => "lan",
            RouteKind::Tailscale => "ts",
            RouteKind::Tunnel => "cf",
            RouteKind::Relay => "relay",
        };
        assert_eq!(route.hint_code(), code);
        let parsed = RouteKind::from_hint_code(code).unwrap();
        assert_eq!(parsed, RouteKind::parse(route.as_str()).unwrap());
        let mut manager = RouteManager::new();
        manager.configure(parsed, "example.invalid");
        manager.report(parsed, true, Some(4), 1).unwrap();
        let selected = manager.select().unwrap();
        assert_eq!(selected.kind, route);
        manager.remove(parsed);
        assert!(!manager.is_current(selected.generation));
        assert!(manager.active().is_none());
        assert!(manager.routes().is_empty());
        assert!(manager.select().is_err());
        assert!(manager.report(parsed, true, None, 2).is_err());
    }
    assert_eq!(RouteKind::from_hint_code(""), None);
}

#[test]
fn qr_query_codec_preserves_unicode_and_reserved_delimiters() {
    let wire = "a%2Bb%20%26%2F%C3%A9%25";
    assert_eq!(percent_encode("a+b &/é%"), wire);
    assert_eq!(percent_decode(wire).as_deref(), Some("a+b &/é%"));
    for invalid in ["%", "%0", "%zz", "%ff"] {
        assert_eq!(percent_decode(invalid), None, "{invalid}");
    }
}

#[test]
fn unavailable_pin_keeps_the_healthy_fallback_stable() {
    let mut manager = RouteManager::new();
    for route in [RouteKind::Tunnel, RouteKind::Relay, RouteKind::Lan] {
        manager.configure(route, "example.invalid");
    }
    manager.pin(Some(RouteKind::Tunnel)).unwrap();
    manager.report(RouteKind::Relay, true, None, 1).unwrap();
    let relay = manager.select().unwrap();
    manager.report(RouteKind::Lan, true, None, 2).unwrap();
    assert_eq!(manager.select().unwrap().generation, relay.generation);
    assert!(manager.is_current(relay.generation));
}

#[test]
fn gateway_routes_reach_invites_and_expired_invites_leave_relay_state() {
    use serde_json::json;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    use tamma_saqr::{
        dpop::{verify_proof, VerifyOptions},
        null_sink,
        qr::PairingQr,
        util::{b64url, sha256},
        Saqr, SaqrConfig,
    };
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(1_800_000_000_000));
    let mut cfg = SaqrConfig::new(dir.path());
    cfg.root_key = Some(Arc::new(tamma_saqr::MemoryRootKeyStore::default()));
    cfg.clock = {
        let clock = clock.clone();
        Arc::new(move || clock.load(Ordering::SeqCst))
    };
    let host = Saqr::open(cfg, null_sink()).unwrap();
    let now = clock.load(Ordering::SeqCst);
    let url = "https://relay.invalid/connect";
    let handle = host.relay_handle().unwrap();
    let proof = host.relay_auth(url).unwrap();
    let verified = verify_proof(
        &proof,
        &VerifyOptions {
            method: "GET",
            url,
            now_ms: now,
            max_age_ms: 5000,
            max_future_skew_ms: 0,
            expected_jkt: Some(&handle),
            expected_nonce: None,
            expected_ath: None,
        },
    )
    .unwrap();
    assert_eq!(verified.jkt, handle);
    host.gateway_route(RouteKind::Relay, Some(url)).unwrap();
    let status = host.call("saqr.status", json!({})).unwrap();
    assert_eq!(status["activeRoute"], "relay");
    let started = host
        .call("device.pair.start", json!({"ttlMs":10000}))
        .unwrap();
    let qr = PairingQr::parse(started["uri"].as_str().unwrap(), now).unwrap();
    assert!(qr
        .routes
        .iter()
        .any(|r| r.kind == RouteKind::Relay && r.address == url));
    let (_, intents) = host.relay_state().unwrap();
    assert_eq!(
        intents,
        [
            json!({"t":"pairing.open","pairingHandle":b64url(&sha256(qr.invitation.as_bytes())),"expiresAt":qr.expires_at_ms})
        ]
    );
    clock.store(qr.expires_at_ms, Ordering::SeqCst);
    assert!(host.relay_state().unwrap().1.is_empty());
    host.gateway_route(RouteKind::Relay, None).unwrap();
    assert!(host.call("remote.status", json!({})).unwrap()["routes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["kind"] != "relay"));
}

#[test]
fn default_service_clock_issues_current_invites_and_unknown_methods_return_not_found() {
    use serde_json::json;
    use tamma_saqr::{null_sink, qr::PairingQr, util::now_ms, ErrorKind, Saqr};
    let dir = tempfile::tempdir().unwrap();
    let host = Saqr::open(memory_keyed(dir.path()), null_sink()).unwrap();
    assert!(Saqr::handles("device.pair.start"));
    let before = now_ms();
    let start = host
        .call("device.pair.start", json!({"ttlMs":10000}))
        .unwrap();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), before).unwrap();
    assert!((before..=now_ms()).contains(&(qr.expires_at_ms - 10000)));
    assert!(!Saqr::handles("unknown"));
    assert_eq!(
        host.call("unknown", json!({})).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        host.event_update("none", "none", 0).unwrap_err().kind,
        ErrorKind::Internal
    );
}

#[test]
fn invalid_configuration_batch_preserves_previous_routes() {
    use serde_json::json;
    use tamma_saqr::{null_sink, ErrorKind, Saqr};
    let dir = tempfile::tempdir().unwrap();
    let host = Saqr::open(memory_keyed(dir.path()), null_sink()).unwrap();
    let routes = || host.call("remote.status", json!({})).unwrap()["routes"].clone();
    let before = routes();
    let err=host.call("remote.route.select",json!({"configure":[{"kind":"relay","address":"fixture.invalid"},{"kind":"lan","address":""}]})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    assert_eq!(routes(), before);
}

/// A config whose root key lives in memory, never the OS keychain.
fn memory_keyed(dir: &std::path::Path) -> tamma_saqr::SaqrConfig {
    let mut cfg = tamma_saqr::SaqrConfig::new(dir);
    cfg.root_key = Some(std::sync::Arc::new(
        tamma_saqr::MemoryRootKeyStore::default(),
    ));
    cfg
}
