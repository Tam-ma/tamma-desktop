//! Device-side protocol (the phone's half, for Rust remote clients and end-to-end tests).
//!
//! Mirrors what `apps/mobile` does on device: verify the host bundle against the QR pins,
//! derive the SAS, send the provisional pairing request inside Noise IK message 1, open
//! approved sessions, send DPoP-bound commands over Noise records and seal offline envelopes.

use ed25519_dalek::SigningKey;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::dpop::{ath_for, build_proof, ProofClaims};
use crate::envelope::{FrameHeader, FrameType};
use crate::error::{codes, Result, SaqrError};
use crate::keys::{DeviceKeys, HostKeyBundle, VerifiedHostKeys};
use crate::noise::{prologue, Initiator, Transport};
use crate::qr::PairingQr;
use crate::record::{
    encode_records, seal_frame, split_records, Reassembler, DEFAULT_REASSEMBLY_TIMEOUT_MS,
};
use crate::sas::{derive_sas, SasTranscript};
use crate::sealed::{self, Purpose};
use crate::util::{b64url, b64url_array, random_id};

/// Base of the in-channel DPoP `htu` values (a reserved `.invalid` origin: these proofs are
/// verified by the host gateway, never by an HTTP server).
pub const HTU_BASE: &str = "https://saqr.tamma.invalid/v1/hosts/";

/// The `htu` for a host endpoint (`pair`, `session` or `rpc`).
pub fn htu(host_id: &str, endpoint: &str) -> String {
    format!("{HTU_BASE}{host_id}/{endpoint}")
}

fn protocol_error(message: &'static str) -> SaqrError {
    SaqrError::invalid(codes::FRAME_MALFORMED, message)
}

/// Provisional pairing (phone or desktop peer side).
#[derive(Debug)]
pub struct PairingClient<'a> {
    device: &'a DeviceKeys,
    qr: PairingQr,
    host: VerifiedHostKeys,
    nonce: String,
    label: String,
    platform: String,
    device_kind: String,
    remote_host_id: Option<String>,
    account_subject: Option<String>,
}

impl<'a> PairingClient<'a> {
    /// Verifies the fetched bundle against the scanned QR (host-key substitution fails here).
    pub fn new(
        device: &'a DeviceKeys,
        qr: PairingQr,
        bundle: &HostKeyBundle,
        label: &str,
        platform: &str,
    ) -> Result<Self> {
        let host = bundle.verify(
            &qr.host_id,
            &qr.host_signing_fingerprint,
            &qr.host_noise_fingerprint,
        )?;
        Ok(PairingClient {
            device,
            qr,
            host,
            nonce: random_id::<16>(),
            label: label.to_owned(),
            platform: platform.to_owned(),
            device_kind: "phone".to_owned(),
            remote_host_id: None,
            account_subject: None,
        })
    }

    /// Marks this pairing request as coming from another desktop computer owned by `account_subject`.
    pub fn with_desktop_peer(
        mut self,
        remote_host_id: impl Into<String>,
        account_subject: impl Into<String>,
    ) -> Self {
        self.device_kind = "desktop".to_owned();
        self.remote_host_id = Some(remote_host_id.into());
        self.account_subject = Some(account_subject.into());
        self
    }

    fn transcript(&self) -> (String, String, String) {
        (
            self.device.jkt(),
            self.device.noise_fingerprint(),
            self.nonce.clone(),
        )
    }

    fn canonical(&self) -> String {
        let (jkt, nfp, nonce) = self.transcript();
        SasTranscript {
            host_signing_fingerprint: &self.qr.host_signing_fingerprint,
            host_noise_fingerprint: &self.qr.host_noise_fingerprint,
            device_jkt: &jkt,
            device_noise_fingerprint: &nfp,
            invitation: &self.qr.invitation,
            nonce: &nonce,
        }
        .canonical()
    }

    /// The code this phone displays.
    pub fn sas(&self) -> String {
        let (jkt, nfp, nonce) = self.transcript();
        derive_sas(&SasTranscript {
            host_signing_fingerprint: &self.qr.host_signing_fingerprint,
            host_noise_fingerprint: &self.qr.host_noise_fingerprint,
            device_jkt: &jkt,
            device_noise_fingerprint: &nfp,
            invitation: &self.qr.invitation,
            nonce: &nonce,
        })
    }

    /// Noise IK message 1 carrying the pairing request and a DPoP proof of key possession bound
    /// (`ath`) to the SAS transcript.
    pub fn request(&self, now_ms: u64) -> Result<(Vec<u8>, Initiator)> {
        let jti = random_id::<16>();
        let ath = ath_for(self.canonical().as_bytes());
        let host_htu = htu(&self.qr.host_id, "pair");
        let proof = build_proof(
            self.device.signing_key(),
            &ProofClaims {
                htm: "POST",
                htu: &host_htu,
                now_ms,
                jti: &jti,
                nonce: None,
                ath: Some(&ath),
            },
        );
        let mut payload = json!({
            "t": "pair.request",
            "invitation": self.qr.invitation,
            "deviceId": self.device.device_id,
            "label": self.label,
            "platform": self.platform,
            "deviceKind": self.device_kind,
            "jwk": {"kty": "OKP", "crv": "Ed25519", "x": b64url(&self.device.signing_public())},
            "noiseFingerprint": self.device.noise_fingerprint(),
            "nonce": self.nonce,
            "dpop": proof,
        });
        if let Some(remote_host_id) = &self.remote_host_id {
            payload["remoteHostId"] = json!(remote_host_id);
        }
        if let Some(account_subject) = &self.account_subject {
            payload["accountSubject"] = json!(account_subject);
        }
        let mut init = Initiator::new(
            self.device.noise_secret(),
            self.host.noise,
            &prologue(&self.qr.host_id),
        );
        let m1 = init.write_message1(&serde_json::to_vec(&payload).unwrap_or_default())?;
        Ok((m1, init))
    }

    /// Reads the host's provisional answer (`pair.pending`).
    pub fn read_response(init: Initiator, message: &[u8]) -> Result<Value> {
        let (payload, _transport) = init.read_message2(message)?; // provisional: discarded
        serde_json::from_slice(&payload).map_err(|_| protocol_error("bad pairing response"))
    }
}

/// A session handshake in flight.
#[derive(Debug)]
pub struct PendingSession {
    init: Initiator,
    host_id: String,
    device_id: String,
    signing: SigningKey,
}

/// Starts a session: Noise IK message 1 with a fresh DPoP proof and an optional resume cursor.
pub fn open_session(
    device: &DeviceKeys,
    host_id: &str,
    host_noise_public: [u8; 32],
    now_ms: u64,
    resume: Option<(&str, u64)>,
) -> Result<(Vec<u8>, PendingSession)> {
    open_session_with(device, host_id, host_noise_public, now_ms, resume, None)
}

/// The first session of a desktop-to-desktop pairing (issue #288): like [`open_session`], with
/// this computer's half of the two-way completion exchange (`offer`, from
/// [`crate::Saqr::peer_pairing_offer`]) inside Noise IK message 1. The other computer answers
/// with its half in the grant ([`SessionClient::reciprocal`]).
pub fn open_pairing_session(
    device: &DeviceKeys,
    host_id: &str,
    host_noise_public: [u8; 32],
    now_ms: u64,
    offer: &Value,
) -> Result<(Vec<u8>, PendingSession)> {
    open_session_with(
        device,
        host_id,
        host_noise_public,
        now_ms,
        None,
        Some(offer),
    )
}

fn open_session_with(
    device: &DeviceKeys,
    host_id: &str,
    host_noise_public: [u8; 32],
    now_ms: u64,
    resume: Option<(&str, u64)>,
    offer: Option<&Value>,
) -> Result<(Vec<u8>, PendingSession)> {
    let jti = random_id::<16>();
    let session_htu = htu(host_id, "session");
    let proof = build_proof(
        device.signing_key(),
        &ProofClaims {
            htm: "POST",
            htu: &session_htu,
            now_ms,
            jti: &jti,
            nonce: None,
            ath: None,
        },
    );
    let mut payload = json!({"t": "session.open", "deviceId": device.device_id, "dpop": proof});
    if let Some((store_id, after_seq)) = resume {
        payload["storeId"] = json!(store_id);
        payload["afterSeq"] = json!(after_seq);
    }
    if let Some(offer) = offer {
        payload["reciprocal"] = offer.clone();
    }
    let mut init = Initiator::new(device.noise_secret(), host_noise_public, &prologue(host_id));
    let m1 = init.write_message1(&serde_json::to_vec(&payload).unwrap_or_default())?;
    Ok((
        m1,
        PendingSession {
            init,
            host_id: host_id.to_owned(),
            device_id: device.device_id.clone(),
            signing: device.signing_key().clone(),
        },
    ))
}

impl PendingSession {
    /// Completes the handshake and reads the session grant.
    pub fn finish(self, message: &[u8]) -> Result<SessionClient> {
        let (payload, transport) = self.init.read_message2(message)?;
        let v: Value =
            serde_json::from_slice(&payload).map_err(|_| protocol_error("bad session grant"))?;
        let field = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let secret: [u8; 32] = v["envelope"]["secret"]
            .as_str()
            .and_then(b64url_array)
            .ok_or_else(|| protocol_error("session grant lacks an envelope secret"))?;
        let ath = ath_for(&transport.handshake_hash());
        Ok(SessionClient {
            host_id: self.host_id,
            device_id: self.device_id,
            signing: self.signing,
            transport,
            reassembler: Reassembler::new(DEFAULT_REASSEMBLY_TIMEOUT_MS),
            session_id: field("sessionId")
                .ok_or_else(|| protocol_error("session grant lacks an id"))?,
            binding_nonce: field("bindingNonce")
                .ok_or_else(|| protocol_error("session grant lacks a nonce"))?,
            ath,
            generation: v["generation"].as_u64().unwrap_or(0),
            envelope_epoch: u32::try_from(v["envelope"]["epoch"].as_u64().unwrap_or(0))
                .unwrap_or(0),
            envelope_secret: Zeroizing::new(secret),
            grant: v,
        })
    }
}

/// An open device session.
pub struct SessionClient {
    pub host_id: String,
    pub device_id: String,
    signing: SigningKey,
    transport: Transport,
    reassembler: Reassembler,
    pub session_id: String,
    binding_nonce: String,
    ath: String,
    pub generation: u64,
    pub envelope_epoch: u32,
    envelope_secret: Zeroizing<[u8; 32]>,
    /// The decrypted session grant (minus nothing: callers must not log it).
    grant: Value,
}

impl std::fmt::Debug for SessionClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionClient")
            .field("session_id", &self.session_id)
            .field("device_id", &self.device_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl SessionClient {
    /// The resume plan the host sent in the grant, if any.
    pub fn resume_plan(&self) -> Option<&Value> {
        self.grant.get("resume")
    }

    /// The other computer's half of a two-way desktop pairing (issue #288), when the session
    /// was opened with [`open_pairing_session`]: public data only, authenticated by the host's
    /// pinned Noise key.
    pub fn reciprocal(&self) -> Option<&Value> {
        self.grant.get("reciprocal").filter(|v| v.is_object())
    }

    /// The per-epoch envelope secret granted by the host over Noise IK.
    pub fn envelope_secret(&self) -> &[u8; 32] {
        &self.envelope_secret
    }

    /// The DPoP proof for one live command (nonce + Noise channel binding).
    pub fn proof(&self, now_ms: u64) -> String {
        let jti = random_id::<16>();
        let rpc = htu(&self.host_id, "rpc");
        build_proof(
            &self.signing,
            &ProofClaims {
                htm: "POST",
                htu: &rpc,
                now_ms,
                jti: &jti,
                nonce: Some(&self.binding_nonce),
                ath: Some(&self.ath),
            },
        )
    }

    /// Encrypts a command frame with an explicit proof (lets tests replay a proof).
    pub fn command_with_proof(
        &mut self,
        method: &str,
        params: Value,
        command_id: &str,
        proof: &str,
    ) -> Result<Vec<u8>> {
        let frame =
            json!({"method": method, "params": params, "commandId": command_id, "dpop": proof});
        let records = seal_frame(
            &mut self.transport,
            &serde_json::to_vec(&frame).unwrap_or_default(),
        )?;
        Ok(encode_records(&records))
    }

    /// Encrypts a DPoP-bound command into `u16be ‖ record` wire bytes.
    pub fn command(
        &mut self,
        method: &str,
        params: Value,
        command_id: &str,
        now_ms: u64,
    ) -> Result<Vec<u8>> {
        let proof = self.proof(now_ms);
        self.command_with_proof(method, params, command_id, &proof)
    }

    /// Authenticates and decodes a reply.
    pub fn read_reply(&mut self, wire: &[u8], now_ms: u64) -> Result<Value> {
        let mut out = None;
        for r in split_records(wire)? {
            out = self.reassembler.push(&mut self.transport, r, now_ms)?;
        }
        let frame = out.ok_or_else(|| protocol_error("incomplete reply"))?;
        serde_json::from_slice(&frame).map_err(|_| protocol_error("bad reply"))
    }

    /// Seals an offline command (phone-to-host) for relay holding.
    pub fn seal_offline(
        &self,
        method: &str,
        params: Value,
        command_id: &str,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<Vec<u8>> {
        let expires_at = now_ms + ttl_ms;
        let header = FrameHeader {
            v: 1,
            host_id: self.host_id.clone(),
            device_id: self.device_id.clone(),
            frame_type: if method == "orc.prompt" {
                FrameType::Prompt
            } else {
                FrameType::Command
            },
            holdable: true,
            command_id: Some(command_id.to_owned()),
            dedupe_key: None,
        };
        let body = json!({
            "hostId": self.host_id,
            "deviceId": self.device_id,
            "commandId": command_id,
            "expectedGeneration": self.generation,
            "expiresAt": expires_at,
            "method": method,
            "params": params,
        });
        sealed::seal(
            &self.envelope_secret,
            &header,
            Purpose::PhoneToHost,
            self.envelope_epoch,
            expires_at,
            &serde_json::to_vec(&body).unwrap_or_default(),
        )
    }

    /// Opens a host-to-phone sealed receipt.
    pub fn open_receipt(&self, frame: &[u8], now_ms: u64) -> Result<Value> {
        let parsed = sealed::parse(frame)?;
        if parsed.purpose != Purpose::HostToPhone || parsed.header.device_id != self.device_id {
            return Err(SaqrError::invalid(
                codes::ENVELOPE_PURPOSE,
                "not a receipt for this device",
            ));
        }
        let plain = parsed.open(&self.envelope_secret, now_ms)?;
        serde_json::from_slice(&plain).map_err(|_| protocol_error("bad receipt"))
    }
}
