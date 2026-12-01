#![deny(unsafe_code)]
//! Relay envelope v1 and XChaCha20-Poly1305 sealed offline envelopes, byte-compatible with
//! `@tamma/saqr-protocol` (pinned by `packages/saqr-protocol/fixtures/saqr-vectors.v1.json`).

use tamma_saqr::envelope::{decode_envelope, encode_envelope, FrameHeader, FrameType};
use tamma_saqr::sealed::{self, Purpose};

use crate::error::FfiResult;
use crate::util::take_array32;

/// Relay frame types.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaqrFrameType {
    Command,
    Prompt,
    Webhook,
    Response,
    Event,
    Stream,
    Pairing,
}

impl From<FrameType> for SaqrFrameType {
    fn from(t: FrameType) -> Self {
        match t {
            FrameType::Command => SaqrFrameType::Command,
            FrameType::Prompt => SaqrFrameType::Prompt,
            FrameType::Webhook => SaqrFrameType::Webhook,
            FrameType::Response => SaqrFrameType::Response,
            FrameType::Event => SaqrFrameType::Event,
            FrameType::Stream => SaqrFrameType::Stream,
            FrameType::Pairing => SaqrFrameType::Pairing,
        }
    }
}

impl From<SaqrFrameType> for FrameType {
    fn from(t: SaqrFrameType) -> Self {
        match t {
            SaqrFrameType::Command => FrameType::Command,
            SaqrFrameType::Prompt => FrameType::Prompt,
            SaqrFrameType::Webhook => FrameType::Webhook,
            SaqrFrameType::Response => FrameType::Response,
            SaqrFrameType::Event => FrameType::Event,
            SaqrFrameType::Stream => FrameType::Stream,
            SaqrFrameType::Pairing => FrameType::Pairing,
        }
    }
}

/// Envelope key purpose separation.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaqrPurpose {
    PhoneToHost,
    HostToPhone,
    LocalStorage,
}

impl TryFrom<Purpose> for SaqrPurpose {
    type Error = tamma_saqr::SaqrError;

    fn try_from(p: Purpose) -> Result<Self, Self::Error> {
        match p {
            Purpose::PhoneToHost => Ok(SaqrPurpose::PhoneToHost),
            Purpose::HostToPhone => Ok(SaqrPurpose::HostToPhone),
            Purpose::LocalStorage => Ok(SaqrPurpose::LocalStorage),
            Purpose::DesktopPeer => Err(tamma_saqr::SaqrError::invalid(
                tamma_saqr::codes::ENVELOPE_PURPOSE,
                "desktop peer envelopes are not accepted by mobile clients",
            )),
        }
    }
}

impl From<SaqrPurpose> for Purpose {
    fn from(p: SaqrPurpose) -> Self {
        match p {
            SaqrPurpose::PhoneToHost => Purpose::PhoneToHost,
            SaqrPurpose::HostToPhone => Purpose::HostToPhone,
            SaqrPurpose::LocalStorage => Purpose::LocalStorage,
        }
    }
}

/// The routing header (routing metadata only).
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrFrameHeader {
    pub v: u8,
    pub host_id: String,
    pub device_id: String,
    pub frame_type: SaqrFrameType,
    pub holdable: bool,
    pub command_id: Option<String>,
    pub dedupe_key: Option<String>,
}

impl From<FrameHeader> for SaqrFrameHeader {
    fn from(h: FrameHeader) -> Self {
        SaqrFrameHeader {
            v: h.v,
            host_id: h.host_id,
            device_id: h.device_id,
            frame_type: h.frame_type.into(),
            holdable: h.holdable,
            command_id: h.command_id,
            dedupe_key: h.dedupe_key,
        }
    }
}

impl From<SaqrFrameHeader> for FrameHeader {
    fn from(h: SaqrFrameHeader) -> Self {
        FrameHeader {
            v: h.v,
            host_id: h.host_id,
            device_id: h.device_id,
            frame_type: h.frame_type.into(),
            holdable: h.holdable,
            command_id: h.command_id,
            dedupe_key: h.dedupe_key,
        }
    }
}

/// A decoded relay envelope.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrRelayEnvelope {
    pub header: SaqrFrameHeader,
    /// The exact header JSON as transmitted.
    pub header_json: String,
    pub body: Vec<u8>,
}

/// An authenticated, decrypted sealed envelope.
#[derive(uniffi::Record, Clone, PartialEq, Eq)]
pub struct SaqrOpenedEnvelope {
    pub header: SaqrFrameHeader,
    pub purpose: SaqrPurpose,
    pub epoch: u32,
    pub expires_at_ms: u64,
    pub plaintext: Vec<u8>,
}

impl std::fmt::Debug for SaqrOpenedEnvelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaqrOpenedEnvelope")
            .field("header", &self.header)
            .field("purpose", &self.purpose)
            .field("epoch", &self.epoch)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

/// Wraps an (already opaque) body in relay envelope v1.
#[uniffi::export]
pub fn encode_relay_envelope(header: SaqrFrameHeader, body: Vec<u8>) -> FfiResult<Vec<u8>> {
    Ok(encode_envelope(&header.into(), &body)?)
}

/// Decodes and validates relay envelope v1 (unknown header fields are refused).
#[uniffi::export]
pub fn decode_relay_envelope(frame: Vec<u8>) -> FfiResult<SaqrRelayEnvelope> {
    let env = decode_envelope(&frame)?;
    Ok(SaqrRelayEnvelope {
        header: env.header.into(),
        header_json: String::from_utf8_lossy(env.header_bytes).into_owned(),
        body: env.body.to_vec(),
    })
}

/// Seals `plaintext` into a complete relay frame under a fresh random 192-bit nonce. The key
/// is HKDF-derived per purpose/host/device/epoch from the caller's 32-byte envelope secret.
#[uniffi::export]
pub fn seal_envelope(
    envelope_secret: Vec<u8>,
    header: SaqrFrameHeader,
    purpose: SaqrPurpose,
    epoch: u32,
    expires_at_ms: u64,
    plaintext: Vec<u8>,
) -> FfiResult<Vec<u8>> {
    let ikm = take_array32(envelope_secret, "envelope secrets are 32 bytes")?;
    Ok(sealed::seal(
        &ikm,
        &header.into(),
        purpose.into(),
        epoch,
        expires_at_ms,
        &plaintext,
    )?)
}

/// Authenticates and decrypts a sealed frame (expiry, AAD binding of routing header, purpose,
/// epoch and expiry). With `expected_purpose`, a frame for another purpose is refused with
/// `ENVELOPE.PURPOSE_MISMATCH` before any decryption.
#[uniffi::export]
pub fn open_envelope(
    envelope_secret: Vec<u8>,
    frame: Vec<u8>,
    expected_purpose: Option<SaqrPurpose>,
    now_ms: u64,
) -> FfiResult<SaqrOpenedEnvelope> {
    let ikm = take_array32(envelope_secret, "envelope secrets are 32 bytes")?;
    let parsed = sealed::parse(&frame)?;
    if let Some(p) = expected_purpose {
        if Purpose::from(p) != parsed.purpose {
            return Err(tamma_saqr::SaqrError::invalid(
                tamma_saqr::codes::ENVELOPE_PURPOSE,
                "envelope purpose does not match",
            )
            .into());
        }
    }
    let purpose = SaqrPurpose::try_from(parsed.purpose)?;
    let plain = parsed.open(&ikm, now_ms)?;
    Ok(SaqrOpenedEnvelope {
        header: parsed.header.clone().into(),
        purpose,
        epoch: parsed.epoch,
        expires_at_ms: parsed.expires_at_ms,
        plaintext: plain.to_vec(),
    })
}
