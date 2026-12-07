//! The bridge reproduces `packages/saqr-protocol/fixtures/saqr-vectors.v1.json` exactly —
//! the same bytes the Rust core, the TypeScript protocol and the Swift reference adapter pin.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{fixture, hex, s, seed, unhex};
use tamma_saqr_ffi::*;

fn device() -> std::sync::Arc<SaqrDeviceKeys> {
    SaqrDeviceKeys::restore(SaqrSecretMaterial {
        device_id: "device_vector_01".into(),
        signing_seed: seed("device-signing").to_vec(),
        noise_secret: seed("device-noise").to_vec(),
    })
    .unwrap()
}

fn vector_header(v: &serde_json::Value) -> SaqrFrameHeader {
    SaqrFrameHeader {
        v: 1,
        host_id: s(v, &["envelope", "header", "hostId"]).into(),
        device_id: s(v, &["envelope", "header", "deviceId"]).into(),
        frame_type: SaqrFrameType::Prompt,
        holdable: true,
        command_id: Some(s(v, &["envelope", "header", "commandId"]).into()),
        dedupe_key: None,
    }
}

#[test]
fn sas_matches_the_pinned_code_and_canonical_transcript() {
    let v = fixture();
    let t = SaqrSasTranscript {
        host_signing_fingerprint: s(&v, &["sas", "hostSigningFingerprint"]).into(),
        host_noise_fingerprint: s(&v, &["sas", "hostNoiseFingerprint"]).into(),
        device_jkt: s(&v, &["sas", "deviceJkt"]).into(),
        device_noise_fingerprint: s(&v, &["sas", "deviceNoiseFingerprint"]).into(),
        invitation: s(&v, &["sas", "invitation"]).into(),
        nonce: s(&v, &["sas", "nonce"]).into(),
    };
    assert_eq!(sas_canonical(t.clone()), s(&v, &["sas", "canonical"]));
    assert_eq!(derive_sas(t), s(&v, &["sas", "sas"]));
    assert!(sas_matches("2SGQ".into(), "2sgq".into()));
    assert!(sas_matches("2S0Q".into(), "2-s-o-q".into()));
    assert!(!sas_matches("2SGQ".into(), "2SGR".into()));
    assert_eq!(normalize_sas(" i-l o ".into()), "110");
}

#[test]
fn device_keys_reproduce_the_pinned_public_material() {
    let v = fixture();
    let d = device();
    assert_eq!(d.jkt(), s(&v, &["sas", "deviceJkt"]));
    assert_eq!(
        d.noise_fingerprint(),
        s(&v, &["sas", "deviceNoiseFingerprint"])
    );
    assert_eq!(
        d.signing_public_b64url(),
        s(&v, &["sas", "deviceSigningPublic"])
    );
    assert_eq!(
        dpop_jwk_thumbprint(d.signing_public()).unwrap(),
        s(&v, &["dpop", "jkt"])
    );
    // Keystore round trip preserves identity.
    let again = SaqrDeviceKeys::restore(d.export_for_keystore()).unwrap();
    assert_eq!(again.jkt(), d.jkt());
    assert_eq!(again.noise_public(), d.noise_public());
    let dbg = format!("{:?}", d.export_for_keystore());
    assert!(!dbg.contains("signing_seed"), "Debug must redact secrets");
}

#[test]
fn dpop_proof_is_byte_identical_to_the_vector() {
    let v = fixture();
    let segments: Vec<&str> = v["dpop"]["proofSegments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(
        dpop_ath(b"vector-channel-binding".to_vec()),
        s(&v, &["dpop", "ath"])
    );
    let proof = build_dpop_proof(
        device(),
        SaqrDpopClaims {
            htm: "POST".into(),
            htu: s(&v, &["dpop", "htu"]).into(),
            now_ms: v["dpop"]["nowMs"].as_u64().unwrap(),
            jti: s(&v, &["dpop", "jti"]).into(),
            nonce: Some(s(&v, &["dpop", "nonce"]).into()),
            ath: Some(s(&v, &["dpop", "ath"]).into()),
        },
    );
    assert_eq!(proof, segments.join("."));
    assert_eq!(
        saqr_htu("host_vector_0000000001".into(), "rpc".into()),
        s(&v, &["dpop", "htu"])
    );
}

#[test]
fn relay_envelope_is_byte_identical_to_the_vector() {
    let v = fixture();
    let body = unhex(s(&v, &["envelope", "bodyHex"]));
    let frame = encode_relay_envelope(vector_header(&v), body.clone()).unwrap();
    assert_eq!(hex(&frame), s(&v, &["envelope", "frameHex"]));
    let decoded = decode_relay_envelope(frame).unwrap();
    assert_eq!(decoded.header, vector_header(&v));
    assert_eq!(decoded.header_json, s(&v, &["envelope", "headerJson"]));
    assert_eq!(decoded.body, body);
}

#[test]
fn sealed_vector_opens_and_rejects_tampering() {
    let v = fixture();
    let ikm = unhex(s(&v, &["sealed", "ikmHex"]));
    assert_eq!(ikm, seed("envelope-secret").to_vec());
    let frame = unhex(s(&v, &["sealed", "frameHex"]));
    let now = 1_800_000_000_000;
    let opened = open_envelope(
        ikm.clone(),
        frame.clone(),
        Some(SaqrPurpose::PhoneToHost),
        now,
    )
    .unwrap();
    assert_eq!(opened.plaintext, s(&v, &["sealed", "plaintext"]).as_bytes());
    let diagnostic = format!("{opened:?}");
    assert!(diagnostic.contains("epoch: 7"));
    assert!(!diagnostic.contains("plaintext"));
    assert!(!diagnostic.contains(&format!("{:?}", opened.plaintext)));
    assert_eq!(opened.epoch, 7);
    assert_eq!(
        opened.expires_at_ms,
        v["sealed"]["expiresAt"].as_u64().unwrap()
    );
    assert_eq!(opened.header, vector_header(&v));

    // Wrong purpose is refused before decryption.
    let err = open_envelope(
        ikm.clone(),
        frame.clone(),
        Some(SaqrPurpose::HostToPhone),
        now,
    )
    .unwrap_err();
    assert_eq!(err.code(), "ENVELOPE.PURPOSE_MISMATCH");
    // Expired.
    let err = open_envelope(ikm.clone(), frame.clone(), None, 1_800_000_060_000).unwrap_err();
    assert_eq!(err.code(), "ENVELOPE.EXPIRED");
    // A flipped ciphertext bit fails authentication.
    let mut bad = frame.clone();
    let last = bad.len() - 1;
    bad[last] ^= 1;
    assert_eq!(
        open_envelope(ikm.clone(), bad, None, now)
            .unwrap_err()
            .code(),
        "ENVELOPE.AUTH_FAILED"
    );
    // Wrong secret length.
    assert_eq!(
        open_envelope(seed("short-secret")[..31].to_vec(), frame, None, now)
            .unwrap_err()
            .code(),
        "FFI.KEY_LENGTH"
    );
}

#[test]
fn seal_uses_fresh_nonces_and_round_trips() {
    let v = fixture();
    let ikm = seed("envelope-secret").to_vec();
    let now = 1_800_000_000_000;
    let a = seal_envelope(
        ikm.clone(),
        vector_header(&v),
        SaqrPurpose::PhoneToHost,
        7,
        now + 60_000,
        b"hello".to_vec(),
    )
    .unwrap();
    let b = seal_envelope(
        ikm.clone(),
        vector_header(&v),
        SaqrPurpose::PhoneToHost,
        7,
        now + 60_000,
        b"hello".to_vec(),
    )
    .unwrap();
    assert_ne!(a, b, "every seal draws a fresh 192-bit nonce");
    assert_eq!(
        open_envelope(ikm, a, None, now).unwrap().plaintext,
        b"hello"
    );
}

#[test]
fn pairing_qr_round_trips_and_refuses_expiry() {
    let now = 1_800_000_000_000;
    let v = fixture();
    let invite = SaqrPairingInvite {
        host_id: "host_vector_0000000001".into(),
        host_signing_fingerprint: s(&v, &["sas", "hostSigningFingerprint"]).into(),
        host_noise_fingerprint: s(&v, &["sas", "hostNoiseFingerprint"]).into(),
        invitation: s(&v, &["sas", "invitation"]).into(),
        expires_at_ms: now + 300_000,
        routes: vec![
            SaqrRouteHint {
                kind: SaqrRouteKind::Lan,
                address: "192.168.1.20:7443".into(),
            },
            SaqrRouteHint {
                kind: SaqrRouteKind::Relay,
                address: "wss://relay.example.invalid/v1".into(),
            },
        ],
    };
    let uri = encode_pairing_qr(invite.clone());
    assert!(uri.starts_with("tamma://pair?v=1&"));
    assert_eq!(parse_pairing_qr(uri.clone(), now).unwrap(), invite);
    assert_eq!(
        parse_pairing_qr(uri.clone(), now + 300_000)
            .unwrap_err()
            .code(),
        "PAIRING.INVITATION_EXPIRED"
    );
    assert_eq!(
        parse_pairing_qr("https://example.invalid".into(), now)
            .unwrap_err()
            .code(),
        "PAIRING.QR_MALFORMED"
    );
    assert_eq!(saqr_protocol_version(), 1);
}
