//! Length-prefixed frame codec.
//!
//! ```text
//! +----------------------+-----------+----------------------+
//! | u32 BE body length L | kind (u8) | payload (L - 1 bytes) |
//! +----------------------+-----------+----------------------+
//! ```
//!
//! `L` covers the kind byte and payload and must lie in `[2, 1 MiB]`. Length and kind are
//! validated from the 5-byte header **before** any buffer is reserved for the body or any
//! payload is decoded, so an oversized or malformed frame cannot make the daemon allocate.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tamma_core::MAX_FRAME_BYTES;
use tokio_util::codec::{Decoder, Encoder};

/// Bytes in the length prefix.
pub const HEADER_LEN: usize = 4;
/// Smallest legal body: kind byte + one payload byte.
pub const MIN_BODY_LEN: usize = 2;

/// Frame payload encodings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    /// UTF-8 JSON-RPC 2.0 control frame.
    Json = 0x01,
    /// CBOR stream frame. Reserved: only legal after negotiation, which this build never
    /// offers, so it is rejected like an unknown kind.
    Cbor = 0x02,
}

impl FrameKind {
    fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x01 => Some(FrameKind::Json),
            0x02 => Some(FrameKind::Cbor),
            _ => None,
        }
    }
}

/// A decoded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub payload: Bytes,
}

impl Frame {
    pub fn json(payload: impl Into<Bytes>) -> Self {
        Frame {
            kind: FrameKind::Json,
            payload: payload.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame body of {len} bytes exceeds the {max} byte ceiling")]
    TooLarge { len: usize, max: usize },
    #[error("malformed frame length {len} (minimum {MIN_BODY_LEN})")]
    BadLength { len: usize },
    #[error("unsupported or unnegotiated frame kind 0x{kind:02x}")]
    BadKind { kind: u8 },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Stateless frame codec; `allow_cbor` stays `false` until CBOR is negotiated.
#[derive(Debug, Clone, Default)]
pub struct FrameCodec {
    pub allow_cbor: bool,
}

impl FrameCodec {
    fn check_kind(&self, byte: u8) -> Result<FrameKind, FrameError> {
        match FrameKind::from_byte(byte) {
            Some(FrameKind::Json) => Ok(FrameKind::Json),
            Some(FrameKind::Cbor) if self.allow_cbor => Ok(FrameKind::Cbor),
            _ => Err(FrameError::BadKind { kind: byte }),
        }
    }
}

impl Decoder for FrameCodec {
    type Item = Frame;
    type Error = FrameError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Frame>, FrameError> {
        if src.len() < HEADER_LEN {
            return Ok(None);
        }
        let len = u32::from_be_bytes([src[0], src[1], src[2], src[3]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge {
                len,
                max: MAX_FRAME_BYTES,
            });
        }
        if len < MIN_BODY_LEN {
            return Err(FrameError::BadLength { len });
        }
        if src.len() > HEADER_LEN {
            self.check_kind(src[HEADER_LEN])?;
        }
        if src.len() < HEADER_LEN + len {
            // Safe: `len` is bounded by the ceiling above.
            src.reserve(HEADER_LEN + len - src.len());
            return Ok(None);
        }
        src.advance(HEADER_LEN);
        let kind = self.check_kind(src.get_u8())?;
        let payload = src.split_to(len - 1).freeze();
        Ok(Some(Frame { kind, payload }))
    }
}

impl Encoder<Frame> for FrameCodec {
    type Error = FrameError;

    fn encode(&mut self, frame: Frame, dst: &mut BytesMut) -> Result<(), FrameError> {
        let len = frame.payload.len() + 1;
        if len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge {
                len,
                max: MAX_FRAME_BYTES,
            });
        }
        if len < MIN_BODY_LEN {
            return Err(FrameError::BadLength { len });
        }
        dst.reserve(HEADER_LEN + len);
        dst.put_u32(len as u32);
        dst.put_u8(frame.kind as u8);
        dst.extend_from_slice(&frame.payload);
        Ok(())
    }
}

/// Encodes one JSON frame into a standalone buffer (used by clients and tests).
pub fn encode_json(payload: &[u8]) -> Result<BytesMut, FrameError> {
    let mut buf = BytesMut::new();
    FrameCodec::default().encode(Frame::json(Bytes::copy_from_slice(payload)), &mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(len: u32, kind: u8) -> BytesMut {
        let mut b = BytesMut::new();
        b.put_u32(len);
        b.put_u8(kind);
        b
    }

    #[test]
    fn round_trips_and_handles_partial_and_coalesced_input() {
        let mut codec = FrameCodec::default();
        let mut wire = encode_json(br#"{"a":1}"#).unwrap();
        wire.extend_from_slice(&encode_json(br#"{"b":2}"#).unwrap());
        // Feed byte by byte.
        let mut buf = BytesMut::new();
        let mut out = Vec::new();
        for byte in wire.iter() {
            buf.put_u8(*byte);
            while let Some(f) = codec.decode(&mut buf).unwrap() {
                out.push(f);
            }
        }
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0].payload[..], br#"{"a":1}"#);
        assert_eq!(&out[1].payload[..], br#"{"b":2}"#);
        assert!(buf.is_empty());
    }

    #[test]
    fn accepts_exact_maximum_frame() {
        let payload = vec![b' '; MAX_FRAME_BYTES - 1];
        let mut wire = encode_json(&payload).unwrap();
        let frame = FrameCodec::default().decode(&mut wire).unwrap().unwrap();
        assert_eq!(frame.payload.len(), MAX_FRAME_BYTES - 1);
    }

    #[test]
    fn rejects_max_plus_one_from_the_header_alone() {
        let mut buf = BytesMut::new();
        buf.put_u32((MAX_FRAME_BYTES + 1) as u32);
        let cap_before = buf.capacity();
        let err = FrameCodec::default().decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::TooLarge { .. }));
        assert_eq!(buf.capacity(), cap_before, "no allocation for the body");
        assert!(encode_json(&vec![0u8; MAX_FRAME_BYTES]).is_err());
    }

    #[test]
    fn rejects_zero_tiny_and_bad_kinds() {
        let mut codec = FrameCodec::default();
        for len in [0u32, 1] {
            let mut b = header(len, 1);
            assert!(matches!(
                codec.decode(&mut b),
                Err(FrameError::BadLength { .. })
            ));
        }
        let mut unknown = header(10, 0x7f);
        assert!(matches!(
            codec.decode(&mut unknown),
            Err(FrameError::BadKind { kind: 0x7f })
        ));
        let mut cbor = header(10, 0x02);
        assert!(matches!(
            codec.decode(&mut cbor),
            Err(FrameError::BadKind { kind: 0x02 })
        ));
        let mut negotiated = FrameCodec { allow_cbor: true };
        let mut cbor = header(2, 0x02);
        cbor.put_u8(0xa0);
        assert_eq!(
            negotiated.decode(&mut cbor).unwrap().unwrap().kind,
            FrameKind::Cbor
        );
    }

    #[test]
    fn waits_for_header() {
        let mut codec = FrameCodec::default();
        let mut b = BytesMut::from(&[0u8, 0, 0][..]);
        assert!(codec.decode(&mut b).unwrap().is_none());
    }
}
