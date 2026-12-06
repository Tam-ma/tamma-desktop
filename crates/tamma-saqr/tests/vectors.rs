//! Cross-language test vectors shared with `@tamma/saqr-protocol`
//! (`packages/saqr-protocol/fixtures/saqr-vectors.v1.json`, verified by
//! `packages/saqr-protocol/test/vectors.test.ts`).
//!
//! Inputs are derived from labels (`SHA-256("tamma-saqr-test-vector/<label>")`), never written
//! as literal key bytes. Regenerate with `SAQR_UPDATE_VECTORS=1 cargo test -p tamma-saqr --test vectors`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use serde_json::{json, Value};
use tamma_saqr::dpop::{ath_for, build_proof, jwk_thumbprint, ProofClaims};
use tamma_saqr::envelope::{encode_envelope, FrameHeader, FrameType};
use tamma_saqr::keys::{DeviceKeys, HostIdentity};
use tamma_saqr::sas::{derive_sas, SasTranscript};
use tamma_saqr::sealed::{self, Purpose, Scope};
use tamma_saqr::util::{b64url, fingerprint, sha256};

fn seed(label: &str) -> [u8; 32] {
    sha256(format!("tamma-saqr-test-vector/{label}").as_bytes())
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/saqr-protocol/fixtures/saqr-vectors.v1.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn compute() -> Value {
    let host = HostIdentity::from_secrets(
        "host_vector_0000000001",
        &seed("host-signing"),
        &seed("host-noise"),
    );
    let device = DeviceKeys::from_seeds(
        "device_vector_01",
        &seed("device-signing"),
        &seed("device-noise"),
    );
    let invitation = b64url(&seed("invitation")[..24]);
    let nonce = b64url(&seed("nonce")[..16]);
    let (hsf, hnf, djkt, dnf) = (
        host.signing_fingerprint(),
        host.noise_fingerprint(),
        device.jkt(),
        device.noise_fingerprint(),
    );
    let sas_inputs = SasTranscript {
        host_signing_fingerprint: &hsf,
        host_noise_fingerprint: &hnf,
        device_jkt: &djkt,
        device_noise_fingerprint: &dnf,
        invitation: &invitation,
        nonce: &nonce,
    };
    let sas = derive_sas(&sas_inputs);

    let now_ms = 1_800_000_000_123u64;
    let htu = "https://saqr.tamma.invalid/v1/hosts/host_vector_0000000001/rpc";
    let ath = ath_for(b"vector-channel-binding");
    let proof = build_proof(
        device.signing_key(),
        &ProofClaims {
            htm: "POST",
            htu,
            now_ms,
            jti: "vector-jti-0001",
            nonce: Some("vector-nonce-01"),
            ath: Some(&ath),
        },
    );

    let header = FrameHeader {
        v: 1,
        host_id: host.host_id().to_owned(),
        device_id: device.device_id.clone(),
        frame_type: FrameType::Prompt,
        holdable: true,
        command_id: Some("0194f6c2-7d3e-7a10-8000-00000000c0de".into()),
        dedupe_key: None,
    };
    let opaque = &seed("opaque-body")[..12];
    let framed = encode_envelope(&header, opaque).unwrap();

    let secret = seed("envelope-secret");
    let epoch = 7u32;
    let expires_at = 1_800_000_060_000u64;
    let nonce24: [u8; 24] = seed("envelope-nonce")[..24].try_into().unwrap();
    let plaintext = br#"{"method":"orc.prompt","params":{"text":"vector"}}"#;
    let header_bytes = header.to_bytes().unwrap();
    let key = sealed::derive_key(
        &secret,
        &Scope {
            purpose: Purpose::PhoneToHost,
            host_id: &header.host_id,
            device_id: &header.device_id,
            epoch,
        },
    );
    let aad = sealed::aad(&header_bytes, Purpose::PhoneToHost, epoch, expires_at);
    let sealed_frame = sealed::seal_with_nonce(
        &secret,
        &header,
        Purpose::PhoneToHost,
        epoch,
        expires_at,
        &nonce24,
        plaintext,
    )
    .unwrap();

    json!({
        "version": 1,
        "derivation": "inputs are SHA-256(\"tamma-saqr-test-vector/<label>\"); see crates/tamma-saqr/tests/vectors.rs",
        "sas": {
            "hostSigningPublic": b64url(&host.signing_public()),
            "hostNoisePublic": b64url(&host.noise_public()),
            "deviceSigningPublic": b64url(&device.signing_public()),
            "deviceNoisePublic": b64url(&device.noise_public()),
            "hostSigningFingerprint": host.signing_fingerprint(),
            "hostNoiseFingerprint": host.noise_fingerprint(),
            "deviceJkt": device.jkt(),
            "deviceNoiseFingerprint": device.noise_fingerprint(),
            "invitation": invitation,
            "nonce": nonce,
            "canonical": sas_inputs.canonical(),
            "sas": sas,
        },
        "dpop": {
            "deviceSigningSeedLabel": "device-signing",
            "devicePublic": b64url(&device.signing_public()),
            "jkt": jwk_thumbprint(&device.signing_public()),
            "htm": "POST",
            "htu": htu,
            "nowMs": now_ms,
            "jti": "vector-jti-0001",
            "nonce": "vector-nonce-01",
            "ath": ath,
            // Stored as its three JWS segments (joined with "." by consumers).
            "proofSegments": proof.split('.').collect::<Vec<_>>(),
        },
        "envelope": {
            "header": serde_json::to_value(&header).unwrap(),
            "headerJson": String::from_utf8(header_bytes.clone()).unwrap(),
            "bodyHex": hex(opaque),
            "frameHex": hex(&framed),
        },
        "sealed": {
            "ikmLabel": "envelope-secret",
            "ikmHex": hex(&secret),
            "purpose": "phone-to-host",
            "epoch": epoch,
            "expiresAt": expires_at,
            "nonceHex": hex(&nonce24),
            "plaintext": String::from_utf8(plaintext.to_vec()).unwrap(),
            "okmHex": hex(key.as_slice()),
            "aadHex": hex(&aad),
            "frameHex": hex(&sealed_frame),
        },
    })
}

#[test]
fn vectors_match_the_shared_fixture() {
    let computed = compute();
    let path = fixture_path();
    if std::env::var_os("SAQR_UPDATE_VECTORS").is_some() {
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&computed).unwrap() + "\n",
        )
        .unwrap();
    }
    let pinned: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        pinned == computed,
        "Rust output drifted from the pinned cross-language vectors"
    );
}

#[test]
fn vector_inputs_are_self_consistent() {
    let v = compute();
    let s = &v["sas"];
    let pk = |k: &str| tamma_saqr::util::b64url_decode(s[k].as_str().unwrap()).unwrap();
    assert_eq!(
        s["hostSigningFingerprint"],
        json!(fingerprint(&pk("hostSigningPublic")))
    );
    assert_eq!(
        s["deviceNoiseFingerprint"],
        json!(fingerprint(&pk("deviceNoisePublic")))
    );
    let frame = hex_decode(v["sealed"]["frameHex"].as_str().unwrap());
    let parsed = sealed::parse(&frame).unwrap();
    let opened = parsed
        .open(&seed("envelope-secret"), 1_800_000_000_000)
        .unwrap();
    assert_eq!(
        opened.as_slice(),
        v["sealed"]["plaintext"].as_str().unwrap().as_bytes()
    );
}

fn hex_decode(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
