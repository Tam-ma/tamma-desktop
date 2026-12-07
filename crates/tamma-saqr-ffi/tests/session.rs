//! End-to-end: the bridge's pairing and Noise sessions against the host-side Noise responder
//! from `tamma-saqr` (the same primitives the daemon gateway runs).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::seed;
use serde_json::{json, Value};
use tamma_saqr::dpop::ath_for;
use tamma_saqr::keys::HostIdentity;
use tamma_saqr::noise::{prologue, Responder, Transport};
use tamma_saqr::qr::{PairingQr, PAIRING_TTL_MS};
use tamma_saqr::record::{encode_records, seal_frame, split_records, Reassembler};
use tamma_saqr::sealed::{self, Purpose};
use tamma_saqr::util::{b64url, b64url_decode};
use tamma_saqr_ffi::*;

const NOW: u64 = 1_800_000_000_000;

fn host() -> HostIdentity {
    HostIdentity::from_secrets(
        "host_vector_0000000001",
        &seed("host-signing"),
        &seed("host-noise"),
    )
}

fn device() -> Arc<SaqrDeviceKeys> {
    SaqrDeviceKeys::restore(SaqrSecretMaterial {
        device_id: "device_vector_01".into(),
        signing_seed: seed("device-signing").to_vec(),
        noise_secret: seed("device-noise").to_vec(),
    })
    .unwrap()
}

fn qr(host: &HostIdentity) -> String {
    PairingQr {
        host_id: host.host_id().into(),
        host_signing_fingerprint: host.signing_fingerprint(),
        host_noise_fingerprint: host.noise_fingerprint(),
        invitation: b64url(&seed("invitation")[..24]),
        expires_at_ms: NOW + PAIRING_TTL_MS,
        routes: vec![],
    }
    .encode()
}

fn jwt_payload(proof: &str) -> Value {
    let seg = proof.split('.').nth(1).unwrap();
    serde_json::from_slice(&b64url_decode(seg).unwrap()).unwrap()
}

#[test]
fn pairing_session_binds_the_sas_transcript_into_message_one() {
    let host = host();
    let session = SaqrPairingSession::new(
        device(),
        qr(&host),
        host.bundle().into(),
        "Test iPhone".into(),
        "ios".into(),
        NOW,
    )
    .unwrap();
    let sas = session.sas();
    assert_eq!(sas.len(), 4);
    assert_eq!(derive_sas(session.transcript()), sas);

    let m1 = session.request_message(NOW).unwrap();
    let mut responder = Responder::new(host.noise_secret(), &prologue(host.host_id()));
    let (payload, remote_static) = responder.read_message1(&m1).unwrap();
    assert_eq!(remote_static.to_vec(), device().noise_public());
    let req: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(req["t"], "pair.request");
    assert_eq!(req["platform"], "ios");
    assert_eq!(req["nonce"], session.transcript().nonce);
    let claims = jwt_payload(req["dpop"].as_str().unwrap());
    assert_eq!(
        claims["ath"],
        json!(ath_for(sas_canonical(session.transcript()).as_bytes()))
    );
    assert_eq!(
        claims["htu"],
        json!(saqr_htu(host.host_id().into(), "pair".into()))
    );

    let (m2, _t) = responder
        .write_message2(&serde_json::to_vec(&json!({"t": "pair.pending"})).unwrap())
        .unwrap();
    let answer: Value = serde_json::from_str(&session.read_response(m2.clone()).unwrap()).unwrap();
    assert_eq!(answer["t"], "pair.pending");
    assert_eq!(
        session.read_response(m2).unwrap_err().code(),
        "SESSION.STATE"
    );
}

#[test]
fn substituted_host_bundle_is_refused() {
    let host = host();
    let impostor = HostIdentity::from_secrets(
        "host_vector_0000000001",
        &seed("impostor-signing"),
        &seed("impostor-noise"),
    );
    let err = SaqrPairingSession::new(
        device(),
        qr(&host),
        impostor.bundle().into(),
        "x".into(),
        "ios".into(),
        NOW,
    )
    .unwrap_err();
    assert_eq!(err.code(), "PAIRING.HOST_BUNDLE_INVALID");
}

struct Host {
    transport: Transport,
    reassembler: Reassembler,
}

impl Host {
    fn read(&mut self, wire: &[u8]) -> Value {
        let mut out = None;
        for r in split_records(wire).unwrap() {
            out = self.reassembler.push(&mut self.transport, r, NOW).unwrap();
        }
        serde_json::from_slice(&out.unwrap()).unwrap()
    }

    fn reply(&mut self, v: &Value) -> Vec<u8> {
        encode_records(&seal_frame(&mut self.transport, &serde_json::to_vec(v).unwrap()).unwrap())
    }
}

fn open(resume: Option<SaqrSyncCursor>) -> (Arc<SaqrNoiseSession>, Host, SaqrSessionGrant, Value) {
    let host = host();
    let session = SaqrNoiseSession::open(
        device(),
        host.host_id().into(),
        host.noise_public().to_vec(),
        NOW,
        resume,
    )
    .unwrap();
    let mut responder = Responder::new(host.noise_secret(), &prologue(host.host_id()));
    let (payload, _) = responder
        .read_message1(&session.handshake_message())
        .unwrap();
    let open_req: Value = serde_json::from_slice(&payload).unwrap();
    let grant = json!({
        "sessionId": "sess_vector_000001",
        "bindingNonce": "binding-nonce-0001",
        "generation": 3,
        "envelope": {"secret": b64url(&seed("session-envelope")), "epoch": 2},
        "resume": {"kind": "delta", "afterSeq": 40, "headSeq": 42},
    });
    let (m2, transport) = responder
        .write_message2(&serde_json::to_vec(&grant).unwrap())
        .unwrap();
    assert_eq!(
        session
            .command("orc.prompt".into(), "{}".into(), "c1".into(), NOW)
            .unwrap_err()
            .code(),
        "SESSION.STATE"
    );
    let g = session.finish(m2).unwrap();
    (
        session,
        Host {
            transport,
            reassembler: Reassembler::new(30_000),
        },
        g,
        open_req,
    )
}

#[test]
fn noise_session_carries_dpop_bound_commands_and_replies() {
    let (session, mut host, grant, open_req) = open(Some(SaqrSyncCursor {
        store_id: "store_1".into(),
        seq: 40,
    }));
    assert_eq!(open_req["t"], "session.open");
    assert_eq!(open_req["afterSeq"], 40);
    assert_eq!(open_req["storeId"], "store_1");
    assert_eq!(grant.session_id, "sess_vector_000001");
    assert_eq!(grant.generation, 3);
    assert_eq!(grant.envelope_epoch, 2);
    let plan: Value = serde_json::from_str(grant.resume_plan_json.as_deref().unwrap()).unwrap();
    assert_eq!(plan["kind"], "delta");
    assert!(session.is_open());

    let wire = session
        .command(
            "orc.prompt".into(),
            r#"{"threadId":"t1","text":"ship it"}"#.into(),
            "cmd_00000001".into(),
            NOW,
        )
        .unwrap();
    let frame = host.read(&wire);
    assert_eq!(frame["method"], "orc.prompt");
    assert_eq!(frame["commandId"], "cmd_00000001");
    assert_eq!(frame["params"]["text"], "ship it");
    let claims = jwt_payload(frame["dpop"].as_str().unwrap());
    assert_eq!(claims["nonce"], "binding-nonce-0001");
    assert!(
        claims["ath"].is_string(),
        "proof is bound to the Noise channel"
    );

    let reply = host.reply(&json!({"ok": true, "receiptId": "r1"}));
    let got: Value = serde_json::from_str(&session.read_reply(reply, NOW).unwrap()).unwrap();
    assert_eq!(got["receiptId"], "r1");

    // A large frame crosses several Noise records and reassembles.
    let big = "x".repeat(200_000);
    let wire = session
        .command(
            "orc.prompt".into(),
            json!({"text": big}).to_string(),
            "cmd_00000002".into(),
            NOW,
        )
        .unwrap();
    assert!(split_records(&wire).unwrap().len() > 1);
    assert_eq!(
        host.read(&wire)["params"]["text"].as_str().unwrap().len(),
        200_000
    );

    session.close();
    assert!(!session.is_open());
    assert_eq!(
        session.read_reply(vec![], NOW).unwrap_err().code(),
        "SESSION.STATE"
    );
}

#[test]
fn pty_and_unlisted_methods_never_reach_the_wire() {
    let (session, _host, _, _) = open(None);
    for m in [
        "pty.write",
        "pty.attach",
        "terminal.open",
        "shell.exec",
        "workspace.pty.spawn",
    ] {
        assert_eq!(
            session
                .command(m.into(), "{}".into(), "cmd_00000009".into(), NOW)
                .unwrap_err()
                .code(),
            "REMOTE.PTY_FORBIDDEN",
            "{m}"
        );
        assert_eq!(
            session
                .seal_offline(m.into(), "{}".into(), "cmd_00000009".into(), NOW, 60_000)
                .unwrap_err()
                .code(),
            "REMOTE.PTY_FORBIDDEN"
        );
    }
    assert_eq!(
        session
            .command("backup.export".into(), "{}".into(), "c".into(), NOW)
            .unwrap_err()
            .code(),
        "REMOTE.METHOD_FORBIDDEN"
    );
    assert_eq!(
        session
            .seal_offline("task.respond".into(), "{}".into(), "c".into(), NOW, 60_000)
            .unwrap_err()
            .code(),
        "REMOTE.LIVE_REQUIRED"
    );
    assert_eq!(
        session
            .command("orc.prompt".into(), "{not json".into(), "c".into(), NOW)
            .unwrap_err()
            .code(),
        "FFI.INVALID_JSON"
    );
}

#[test]
fn offline_commands_seal_for_the_host_and_receipts_open_on_the_phone() {
    let (session, _host, _, _) = open(None);
    let frame = session
        .seal_offline(
            "orc.prompt".into(),
            r#"{"text":"later"}"#.into(),
            "cmd_00000003".into(),
            NOW,
            60_000,
        )
        .unwrap();
    let secret = seed("session-envelope");
    let parsed = sealed::parse(&frame).unwrap();
    assert_eq!(parsed.purpose, Purpose::PhoneToHost);
    assert_eq!(parsed.epoch, 2);
    let body: Value = serde_json::from_slice(&parsed.open(&secret, NOW).unwrap()).unwrap();
    assert_eq!(body["method"], "orc.prompt");
    assert_eq!(body["expectedGeneration"], 3);

    let receipt = sealed::seal(
        &secret,
        &parsed.header,
        Purpose::HostToPhone,
        2,
        NOW + 60_000,
        br#"{"receiptId":"r9","state":"acked"}"#,
    )
    .unwrap();
    let r: Value = serde_json::from_str(&session.open_receipt(receipt, NOW).unwrap()).unwrap();
    assert_eq!(r["receiptId"], "r9");
}

#[path = "session/restored_identity.rs"]
mod restored_identity;
