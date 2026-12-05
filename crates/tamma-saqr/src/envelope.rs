//! Relay frame envelope v1 — byte-compatible with `@tamma/saqr-protocol` (`envelope.ts`).
//!
//! ```text
//! offset  size  field
//! 0       2     magic "TR" (0x54 0x52)
//! 2       1     envelope version (1)
//! 3       2     header length N (u16, big-endian, 1..2048)
//! 5       N     routing header (UTF-8 JSON, routing metadata only)
//! 5+N     ...   body (opaque to the relay; a sealed envelope for holdable frames)
//! ```
//!
//! The header JSON key order (`v`, `hostId`, `deviceId`, `frameType`, `holdable`,
//! `commandId`, `dedupeKey`) matches `JSON.stringify` of the TypeScript header so both
//! languages produce identical bytes (pinned by the shared vectors).

use serde::{Deserialize, Serialize};

use crate::error::{codes, Result, SaqrError};
use crate::util::is_handle;

pub const MAGIC: [u8; 2] = [0x54, 0x52];
pub const VERSION: u8 = 1;
pub const PREFIX_LEN: usize = 5;
pub const MAX_HEADER_BYTES: usize = 2048;
/// Outer frame cap, inclusive of envelope overhead.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Relay frame types (`FRAME_TYPES` in the TS protocol).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameType {
    Command,
    Prompt,
    Webhook,
    Response,
    Event,
    Stream,
    Pairing,
}

impl FrameType {
    /// Only these may be held for an offline host (never streams).
    pub fn holdable(self) -> bool {
        matches!(
            self,
            FrameType::Command | FrameType::Prompt | FrameType::Webhook
        )
    }
}

/// The routing header (routing metadata only — nothing else may ride here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameHeader {
    pub v: u8,
    pub host_id: String,
    pub device_id: String,
    pub frame_type: FrameType,
    pub holdable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
}

fn malformed() -> SaqrError {
    SaqrError::invalid(
        codes::ENVELOPE_MALFORMED,
        "frame envelope or routing header is malformed",
    )
}

fn is_dedupe_key(s: &str) -> bool {
    (8..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

impl FrameHeader {
    /// Same validation as the relay's `validateHeader`.
    pub fn validate(&self) -> Result<()> {
        let ok = self.v == VERSION
            && is_handle(&self.host_id, 16, 128)
            && is_handle(&self.device_id, 8, 128)
            && self
                .command_id
                .as_deref()
                .is_none_or(|c| is_handle(c, 8, 64))
            && self.dedupe_key.as_deref().is_none_or(is_dedupe_key);
        if !ok {
            return Err(malformed());
        }
        if self.holdable {
            if !self.frame_type.holdable() {
                return Err(SaqrError::invalid(
                    codes::ENVELOPE_MALFORMED,
                    "this frame type cannot be held",
                ));
            }
            if self.command_id.is_none() && self.dedupe_key.is_none() {
                return Err(malformed());
            }
        }
        Ok(())
    }

    /// The dedupe key for a holdable frame: explicit `dedupeKey`, else `commandId`.
    pub fn dedupe_key(&self) -> Option<&str> {
        self.dedupe_key.as_deref().or(self.command_id.as_deref())
    }

    /// Canonical header bytes (what the envelope carries and the sealed AAD binds).
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)
            .expect("invariant: FrameHeader JSON serialization is infallible");
        if bytes.is_empty() || bytes.len() > MAX_HEADER_BYTES {
            return Err(malformed());
        }
        Ok(bytes)
    }
}

/// Wraps an (already encrypted) body in an envelope.
pub fn encode_envelope(header: &FrameHeader, body: &[u8]) -> Result<Vec<u8>> {
    header.validate()?;
    let h = header.to_bytes()?;
    let mut out = Vec::with_capacity(PREFIX_LEN + h.len() + body.len());
    out.extend_from_slice(&MAGIC);
    out.push(VERSION);
    let header_len = u16::try_from(h.len())
        .expect("invariant: FrameHeader::to_bytes caps length at MAX_HEADER_BYTES");
    out.extend_from_slice(&header_len.to_be_bytes());
    out.extend_from_slice(&h);
    out.extend_from_slice(body);
    if out.len() > MAX_FRAME_BYTES {
        return Err(SaqrError::invalid(
            codes::FRAME_TOO_LARGE,
            "frame exceeds the 1 MiB relay limit",
        ));
    }
    Ok(out)
}

/// A decoded envelope borrowing the original frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope<'a> {
    pub header: FrameHeader,
    /// The exact header bytes as transmitted (bound into sealed AAD).
    pub header_bytes: &'a [u8],
    pub body: &'a [u8],
}

/// Decodes and validates an envelope.
pub fn decode_envelope(frame: &[u8]) -> Result<Envelope<'_>> {
    if frame.len() > MAX_FRAME_BYTES {
        return Err(SaqrError::invalid(
            codes::FRAME_TOO_LARGE,
            "frame exceeds the 1 MiB relay limit",
        ));
    }
    if frame.len() < PREFIX_LEN || frame[..2] != MAGIC || frame[2] != VERSION {
        return Err(malformed());
    }
    let n = usize::from(u16::from_be_bytes([frame[3], frame[4]]));
    if n == 0 || n > MAX_HEADER_BYTES || PREFIX_LEN + n > frame.len() {
        return Err(malformed());
    }
    let header_bytes = &frame[PREFIX_LEN..PREFIX_LEN + n];
    let header: FrameHeader = serde_json::from_slice(header_bytes).map_err(|_| malformed())?;
    header.validate()?;
    Ok(Envelope {
        header,
        header_bytes,
        body: &frame[PREFIX_LEN + n..],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> FrameHeader {
        FrameHeader {
            v: 1,
            host_id: "host_0123456789abcdef".into(),
            device_id: "device_01".into(),
            frame_type: FrameType::Prompt,
            holdable: true,
            command_id: Some("cmd_0001".into()),
            dedupe_key: None,
        }
    }

    #[test]
    fn header_json_matches_the_typescript_key_order() {
        let bytes = header().to_bytes().unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            r#"{"v":1,"hostId":"host_0123456789abcdef","deviceId":"device_01","frameType":"prompt","holdable":true,"commandId":"cmd_0001"}"#
        );
    }

    #[test]
    fn round_trip_and_validation() {
        let frame = encode_envelope(&header(), b"opaque").unwrap();
        let env = decode_envelope(&frame).unwrap();
        assert_eq!(env.header, header());
        assert_eq!(env.body, b"opaque");
        let mut h = header();
        h.frame_type = FrameType::Stream;
        assert!(encode_envelope(&h, b"").is_err());
        let mut bad = frame.clone();
        bad[0] = b'X';
        assert_eq!(
            decode_envelope(&bad).map_err(|e| e.code),
            Err(codes::ENVELOPE_MALFORMED)
        );
        let extra = br#"{"v":1,"hostId":"host_0123456789abcdef","deviceId":"device_01","frameType":"prompt","holdable":false,"prompt":"x"}"#;
        let mut f = vec![0x54, 0x52, 1];
        f.extend_from_slice(&(extra.len() as u16).to_be_bytes());
        f.extend_from_slice(extra);
        assert_eq!(
            decode_envelope(&f).map_err(|e| e.code),
            Err(codes::ENVELOPE_MALFORMED)
        );
    }
}
