#![deny(unsafe_code)]
//! Pairing (D7-1): the `tamma://pair?…` QR, the 4-character Crockford SAS and the phone's
//! provisional pairing handshake (Noise IK message 1 carrying a DPoP proof bound to the SAS
//! transcript).

use std::sync::{Arc, Mutex};

use serde_json::json;
use tamma_saqr::client::htu;
use tamma_saqr::dpop::{ath_for, build_proof, ProofClaims};
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::noise::{prologue, Initiator};
use tamma_saqr::qr::{PairingQr, RouteHint};
use tamma_saqr::routes::RouteKind;
use tamma_saqr::sas::{self, SasTranscript};
use tamma_saqr::util::{b64url, random_id};

use crate::error::{codes, FfiResult, SaqrFfiError};
use crate::keys::SaqrDeviceKeys;

/// A connection route, in preference order.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SaqrRouteKind {
    Lan,
    Tailscale,
    Tunnel,
    Relay,
}

impl From<RouteKind> for SaqrRouteKind {
    fn from(k: RouteKind) -> Self {
        match k {
            RouteKind::Lan => SaqrRouteKind::Lan,
            RouteKind::Tailscale => SaqrRouteKind::Tailscale,
            RouteKind::Tunnel => SaqrRouteKind::Tunnel,
            RouteKind::Relay => SaqrRouteKind::Relay,
        }
    }
}

impl From<SaqrRouteKind> for RouteKind {
    fn from(k: SaqrRouteKind) -> Self {
        match k {
            SaqrRouteKind::Lan => RouteKind::Lan,
            SaqrRouteKind::Tailscale => RouteKind::Tailscale,
            SaqrRouteKind::Tunnel => RouteKind::Tunnel,
            SaqrRouteKind::Relay => RouteKind::Relay,
        }
    }
}

/// One untrusted route hint from the QR.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrRouteHint {
    pub kind: SaqrRouteKind,
    pub address: String,
}

/// A decoded, validated pairing invitation (hints and pins only — never secrets).
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrPairingInvite {
    pub host_id: String,
    pub host_signing_fingerprint: String,
    pub host_noise_fingerprint: String,
    pub invitation: String,
    pub expires_at_ms: u64,
    pub routes: Vec<SaqrRouteHint>,
}

impl From<PairingQr> for SaqrPairingInvite {
    fn from(q: PairingQr) -> Self {
        SaqrPairingInvite {
            host_id: q.host_id,
            host_signing_fingerprint: q.host_signing_fingerprint,
            host_noise_fingerprint: q.host_noise_fingerprint,
            invitation: q.invitation,
            expires_at_ms: q.expires_at_ms,
            routes: q
                .routes
                .into_iter()
                .map(|r| SaqrRouteHint {
                    kind: r.kind.into(),
                    address: r.address,
                })
                .collect(),
        }
    }
}

impl From<SaqrPairingInvite> for PairingQr {
    fn from(q: SaqrPairingInvite) -> Self {
        PairingQr {
            host_id: q.host_id,
            host_signing_fingerprint: q.host_signing_fingerprint,
            host_noise_fingerprint: q.host_noise_fingerprint,
            invitation: q.invitation,
            expires_at_ms: q.expires_at_ms,
            routes: q
                .routes
                .into_iter()
                .map(|r| RouteHint {
                    kind: r.kind.into(),
                    address: r.address,
                })
                .collect(),
        }
    }
}

/// Parses and validates a scanned pairing code (expiry, pins, duplicate keys, route hints).
#[uniffi::export]
pub fn parse_pairing_qr(uri: String, now_ms: u64) -> FfiResult<SaqrPairingInvite> {
    Ok(PairingQr::parse(&uri, now_ms)?.into())
}

/// Encodes an invitation as a `tamma://pair?…` URI (desktop twin, used by tests and previews).
#[uniffi::export]
pub fn encode_pairing_qr(invite: SaqrPairingInvite) -> String {
    PairingQr::from(invite).encode()
}

/// Everything both endpoints bind into the SAS.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrSasTranscript {
    pub host_signing_fingerprint: String,
    pub host_noise_fingerprint: String,
    pub device_jkt: String,
    pub device_noise_fingerprint: String,
    pub invitation: String,
    pub nonce: String,
}

impl SaqrSasTranscript {
    fn borrow(&self) -> SasTranscript<'_> {
        SasTranscript {
            host_signing_fingerprint: &self.host_signing_fingerprint,
            host_noise_fingerprint: &self.host_noise_fingerprint,
            device_jkt: &self.device_jkt,
            device_noise_fingerprint: &self.device_noise_fingerprint,
            invitation: &self.invitation,
            nonce: &self.nonce,
        }
    }
}

/// The 4-character Crockford base32 SAS (top 20 bits of SHA-256 over the canonical transcript).
#[uniffi::export]
pub fn derive_sas(transcript: SaqrSasTranscript) -> String {
    sas::derive_sas(&transcript.borrow())
}

/// The newline-joined canonical transcript the SAS (and the pairing proof's `ath`) commits to.
#[uniffi::export]
pub fn sas_canonical(transcript: SaqrSasTranscript) -> String {
    transcript.borrow().canonical()
}

/// Crockford normalization of typed input (case-folded, separators dropped, O→0, I/L→1).
#[uniffi::export]
pub fn normalize_sas(input: String) -> String {
    sas::normalize_sas(&input)
}

/// Constant-time comparison of the expected code with typed input.
#[uniffi::export]
pub fn sas_matches(expected: String, typed: String) -> bool {
    sas::sas_matches(&expected, &typed)
}

/// The host's signed key bundle (public data only).
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrHostKeyBundle {
    pub v: u8,
    pub host_id: String,
    pub signing_key: String,
    pub noise_key: String,
    pub signature: String,
}

impl From<SaqrHostKeyBundle> for HostKeyBundle {
    fn from(b: SaqrHostKeyBundle) -> Self {
        HostKeyBundle {
            v: b.v,
            host_id: b.host_id,
            signing_key: b.signing_key,
            noise_key: b.noise_key,
            signature: b.signature,
        }
    }
}

impl From<HostKeyBundle> for SaqrHostKeyBundle {
    fn from(b: HostKeyBundle) -> Self {
        SaqrHostKeyBundle {
            v: b.v,
            host_id: b.host_id,
            signing_key: b.signing_key,
            noise_key: b.noise_key,
            signature: b.signature,
        }
    }
}

/// The phone's half of provisional pairing: verifies the host bundle against the QR pins,
/// shows the SAS and sends the pairing request inside Noise IK message 1.
#[derive(uniffi::Object)]
pub struct SaqrPairingSession {
    device: DeviceKeys,
    invite: PairingQr,
    host_noise: [u8; 32],
    nonce: String,
    label: String,
    platform: String,
    initiator: Mutex<Option<Initiator>>,
}

impl std::fmt::Debug for SaqrPairingSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaqrPairingSession")
            .field("host_id", &self.invite.host_id)
            .field("device_id", &self.device.device_id)
            .finish_non_exhaustive()
    }
}

#[uniffi::export]
impl SaqrPairingSession {
    /// Parses the QR and verifies the fetched host bundle against its pins (host-key
    /// substitution fails here with `PAIRING.HOST_BUNDLE_INVALID`).
    #[uniffi::constructor]
    pub fn new(
        device: Arc<SaqrDeviceKeys>,
        qr_uri: String,
        bundle: SaqrHostKeyBundle,
        label: String,
        platform: String,
        now_ms: u64,
    ) -> FfiResult<Arc<Self>> {
        let invite = PairingQr::parse(&qr_uri, now_ms)?;
        let host = HostKeyBundle::from(bundle).verify(
            &invite.host_id,
            &invite.host_signing_fingerprint,
            &invite.host_noise_fingerprint,
        )?;
        Ok(Arc::new(SaqrPairingSession {
            device: device.clone_keys(),
            invite,
            host_noise: host.noise,
            nonce: random_id::<16>(),
            label,
            platform,
            initiator: Mutex::new(None),
        }))
    }

    pub fn invite(&self) -> SaqrPairingInvite {
        self.invite.clone().into()
    }

    /// The SAS transcript this phone commits to.
    pub fn transcript(&self) -> SaqrSasTranscript {
        SaqrSasTranscript {
            host_signing_fingerprint: self.invite.host_signing_fingerprint.clone(),
            host_noise_fingerprint: self.invite.host_noise_fingerprint.clone(),
            device_jkt: self.device.jkt(),
            device_noise_fingerprint: self.device.noise_fingerprint(),
            invitation: self.invite.invitation.clone(),
            nonce: self.nonce.clone(),
        }
    }

    /// The code this phone displays for the user to compare with the desktop.
    pub fn sas(&self) -> String {
        derive_sas(self.transcript())
    }

    /// Noise IK message 1 carrying `pair.request` and a DPoP proof whose `ath` binds the SAS
    /// transcript. Calling it again restarts the handshake.
    pub fn request_message(&self, now_ms: u64) -> FfiResult<Vec<u8>> {
        let ath = ath_for(sas_canonical(self.transcript()).as_bytes());
        let jti = random_id::<16>();
        let pair_htu = htu(&self.invite.host_id, "pair");
        let proof = build_proof(
            self.device.signing_key(),
            &ProofClaims {
                htm: "POST",
                htu: &pair_htu,
                now_ms,
                jti: &jti,
                nonce: None,
                ath: Some(&ath),
            },
        );
        let payload = json!({
            "t": "pair.request",
            "invitation": self.invite.invitation,
            "deviceId": self.device.device_id,
            "label": self.label,
            "platform": self.platform,
            "jwk": {"kty": "OKP", "crv": "Ed25519", "x": b64url(&self.device.signing_public())},
            "noiseFingerprint": self.device.noise_fingerprint(),
            "nonce": self.nonce,
            "dpop": proof,
        });
        let mut init = Initiator::new(
            self.device.noise_secret(),
            self.host_noise,
            &prologue(&self.invite.host_id),
        );
        let m1 = init.write_message1(&serde_json::to_vec(&payload).unwrap_or_default())?;
        *self.lock() = Some(init);
        Ok(m1)
    }

    /// Reads the host's provisional answer (`pair.pending` / `pair.rejected`) as JSON.
    pub fn read_response(&self, message: Vec<u8>) -> FfiResult<String> {
        let init = self.lock().take().ok_or_else(|| {
            SaqrFfiError::new(codes::SESSION_STATE, "no pairing request is in flight")
        })?;
        let (payload, _provisional) = init.read_message2(&message)?;
        let v: serde_json::Value = serde_json::from_slice(&payload).map_err(|_| {
            SaqrFfiError::new(tamma_saqr::codes::FRAME_MALFORMED, "bad pairing response")
        })?;
        Ok(v.to_string())
    }
}

impl SaqrPairingSession {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Initiator>> {
        self.initiator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
