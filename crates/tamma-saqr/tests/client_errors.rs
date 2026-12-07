#![allow(clippy::disallowed_types)]
use serde_json::json;
use tamma_saqr::{
    client::{open_session, PairingClient},
    keys::{DeviceKeys, HostIdentity},
    noise::{prologue, Initiator, Responder},
    record::{encode_records, seal_frame},
    util::b64url,
};

#[test]
fn client_requires_a_complete_session_grant_and_decodable_replies() {
    let host = HostIdentity::generate();
    let device = DeviceKeys::generate();
    let prologue = prologue(host.host_id());
    let key = tamma_saqr::util::random_bytes::<32>();
    let secret = b64url(&key);
    let grant = json!({"sessionId":"fixture","bindingNonce":"nonce","envelope":{"epoch":1,"secret":secret}});
    let exchange = |body: &[u8]| {
        let (request, pending) =
            open_session(&device, host.host_id(), host.noise_public(), 1, None).unwrap();
        let mut responder = Responder::new(host.noise_secret(), &prologue);
        assert_eq!(format!("{responder:?}"), "Responder(<noise handshake>)");
        responder.read_message1(&request).unwrap();
        let (reply, transport) = responder.write_message2(body).unwrap();
        (pending.finish(&reply), transport)
    };
    for (body, reason) in [
        (b"{".to_vec(), "bad session grant"),
        (b"{}".to_vec(), "envelope secret"),
        (
            serde_json::to_vec(&json!({"envelope":grant["envelope"]})).unwrap(),
            "lacks an id",
        ),
        (
            serde_json::to_vec(&json!({"envelope":grant["envelope"],"sessionId":"fixture"}))
                .unwrap(),
            "lacks a nonce",
        ),
    ] {
        assert!(exchange(&body).0.unwrap_err().message.contains(reason));
    }
    let (session, mut transport) = exchange(&serde_json::to_vec(&grant).unwrap());
    let mut session = session.unwrap();
    assert!(format!("{session:?}").contains("session_id: \"fixture\""));
    let header = tamma_saqr::envelope::FrameHeader {
        v: 1,
        host_id: host.host_id().into(),
        device_id: device.device_id.clone(),
        frame_type: tamma_saqr::envelope::FrameType::Response,
        holdable: false,
        command_id: None,
        dedupe_key: None,
    };
    let unreadable = tamma_saqr::sealed::seal(
        &key,
        &header,
        tamma_saqr::sealed::Purpose::HostToPhone,
        1,
        100,
        b"unfinished",
    )
    .unwrap();
    assert_eq!(
        session.open_receipt(&unreadable, 1).unwrap_err().message,
        "bad receipt"
    );
    let counters = format!("{transport:?}");
    assert!(counters.contains("sent: 0"));
    let device_debug = format!("{device:?}");
    assert!(device_debug.contains(&device.device_id));
    assert!(!device_debug.contains("secret"));
    assert_eq!(
        session.read_reply(&[], 1).unwrap_err().message,
        "incomplete reply"
    );
    let bad = encode_records(&seal_frame(&mut transport, b"not JSON").unwrap());
    assert_eq!(
        session.read_reply(&bad, 1).unwrap_err().message,
        "bad reply"
    );
    let good = encode_records(&seal_frame(&mut transport, b"{}").unwrap());
    assert_eq!(session.read_reply(&good, 1).unwrap(), json!({}));

    let mut init = Initiator::new(device.noise_secret(), host.noise_public(), &prologue);
    assert_eq!(format!("{init:?}"), "Initiator(<noise handshake>)");
    let request = init.write_message1(b"{}").unwrap();
    let mut responder = Responder::new(host.noise_secret(), &prologue);
    responder.read_message1(&request).unwrap();
    let (bad, _) = responder.write_message2(b"not JSON").unwrap();
    assert!(PairingClient::read_response(init, &bad)
        .unwrap_err()
        .message
        .contains("pair"));
}

#[test]
fn invalid_bundle_material_is_rejected_even_when_its_fingerprint_matches() {
    use tamma_saqr::util::fingerprint;
    let host = HostIdentity::generate();
    let mut bundle = host.bundle();
    bundle.signature = b64url(&[0; 64]);
    assert_eq!(
        bundle
            .verify(
                host.host_id(),
                &host.signing_fingerprint(),
                &host.noise_fingerprint()
            )
            .unwrap_err()
            .code,
        tamma_saqr::codes::BUNDLE_INVALID
    );
    let invalid = (0u8..=255)
        .map(|n| [n; 32])
        .find(|b| ed25519_dalek::VerifyingKey::from_bytes(b).is_err())
        .unwrap();
    bundle.signing_key = b64url(&invalid);
    assert_eq!(
        bundle
            .verify(
                host.host_id(),
                &fingerprint(&invalid),
                &host.noise_fingerprint()
            )
            .unwrap_err()
            .code,
        tamma_saqr::codes::BUNDLE_INVALID
    );
}

#[test]
fn signed_proofs_report_missing_claims_and_unusable_public_keys() {
    use ed25519_dalek::Signer;
    use tamma_saqr::{
        codes,
        dpop::{verify_proof, VerifyOptions},
    };
    let keys = DeviceKeys::generate();
    let options = VerifyOptions {
        method: "GET",
        url: "https://fixture.invalid/",
        now_ms: 1000,
        max_age_ms: 5000,
        max_future_skew_ms: 0,
        expected_jkt: None,
        expected_nonce: None,
        expected_ath: None,
    };
    let header = json!({"typ":"dpop+jwt","alg":"EdDSA","jwk":{"kty":"OKP","crv":"Ed25519","x":b64url(&keys.signing_public())}});
    let payload = json!({"htm":"GET","htu":options.url,"iat":1,"jti":"test-request"});
    let check = |h: &serde_json::Value, p: &serde_json::Value| {
        let data = format!(
            "{}.{}",
            b64url(h.to_string().as_bytes()),
            b64url(p.to_string().as_bytes())
        );
        let sig = keys.signing_key().sign(data.as_bytes());
        verify_proof(&format!("{data}.{}", b64url(&sig.to_bytes())), &options)
    };
    for (field, code) in [("iat", codes::DPOP_STALE), ("jti", codes::DPOP_BAD_JTI)] {
        let mut p = payload.clone();
        p.as_object_mut().unwrap().remove(field);
        assert_eq!(check(&header, &p).unwrap_err().code, code);
    }
    let mut h = header;
    let invalid = (0u8..=255)
        .map(|n| [n; 32])
        .find(|b| ed25519_dalek::VerifyingKey::from_bytes(b).is_err())
        .unwrap();
    for x in [json!(null), json!(b64url(&invalid))] {
        h["jwk"]["x"] = x;
        assert_eq!(check(&h, &payload).unwrap_err().code, codes::DPOP_BAD_JWK);
    }
}
