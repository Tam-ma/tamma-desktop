//! The segment format.
//!
//! A segment starts with a 16-byte header (`"TCTXSEG1"`, version `u32` LE = 1, flags `u32` LE
//! = 0), then frames back to back: `len u32 LE`, `crc u32 LE` (CRC-32 IEEE of the body), and
//! `len` bytes of body, one record as UTF-8 JSON. A body is at most 1 MiB. A sealed segment is
//! the same bytes, zstd-compressed, so offsets stay valid after sealing.

use crate::error::{ContextError, Result};

pub const MAGIC: &[u8; 8] = b"TCTXSEG1";
pub const VERSION: u32 = 1;
pub const HEADER_LEN: u64 = 16;
pub const FRAME_HEAD: u64 = 8;
pub const MAX_BODY: usize = 1 << 20;

pub fn header() -> [u8; 16] {
    let mut h = [0u8; 16];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h
}

/// One frame for `body`. The caller has checked `body.len() <= MAX_BODY`.
pub fn encode(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + FRAME_HEAD as usize);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// A whole frame found by [`scan`]: where it starts and its body length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub offset: u64,
    pub len: u32,
}

/// What a segment's bytes hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    pub frames: Vec<Frame>,
    /// Where the last whole frame ends: the length to truncate to. Zero when the header itself
    /// is torn or wrong, so nothing in the file can be trusted.
    pub valid_end: u64,
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&bytes[at..at + 4]);
    u32::from_le_bytes(b)
}

/// Reads frames until a short, oversized or bad-CRC frame.
pub fn scan(bytes: &[u8]) -> Scan {
    if bytes.len() < HEADER_LEN as usize || bytes[..16] != header() {
        return Scan {
            frames: Vec::new(),
            valid_end: 0,
        };
    }
    let mut frames = Vec::new();
    let mut pos = HEADER_LEN as usize;
    while let Some(len) = frame_at(bytes, pos) {
        frames.push(Frame {
            offset: pos as u64,
            len,
        });
        pos += FRAME_HEAD as usize + len as usize;
    }
    Scan {
        frames,
        valid_end: pos as u64,
    }
}

/// The body length of a whole, valid frame at `pos`.
fn frame_at(bytes: &[u8], pos: usize) -> Option<u32> {
    let head_end = pos + FRAME_HEAD as usize;
    if bytes.len() < head_end {
        return None;
    }
    let len = u32_at(bytes, pos);
    let end = head_end + len as usize;
    let whole = len as usize <= MAX_BODY && bytes.len() >= end;
    (whole && crc32fast::hash(&bytes[head_end..end]) == u32_at(bytes, pos + 4)).then_some(len)
}

/// The body of the frame at `offset` with body length `len`, checked against its CRC.
pub fn body_at(bytes: &[u8], offset: u64, len: u32) -> Result<&[u8]> {
    let pos = offset as usize;
    match frame_at(bytes, pos) {
        Some(found) if found == len => {
            let start = pos + FRAME_HEAD as usize;
            Ok(&bytes[start..start + len as usize])
        }
        _ => Err(ContextError::Corrupt(format!(
            "no valid frame of {len} bytes at offset {offset}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(bodies: &[&[u8]]) -> Vec<u8> {
        let mut seg = header().to_vec();
        for b in bodies {
            seg.extend(encode(b));
        }
        seg
    }

    #[test]
    fn frames_round_trip() {
        let seg = segment(&[b"{\"a\":1}", b"", b"{\"b\":2}"]);
        let scan = scan(&seg);
        assert_eq!(scan.valid_end, seg.len() as u64);
        assert_eq!(scan.frames.len(), 3);
        assert_eq!(scan.frames[0].offset, HEADER_LEN);
        let bodies: Vec<&[u8]> = scan
            .frames
            .iter()
            .map(|f| body_at(&seg, f.offset, f.len).unwrap())
            .collect();
        assert_eq!(bodies, vec![&b"{\"a\":1}"[..], b"", b"{\"b\":2}"]);
    }

    #[test]
    fn header_layout_is_magic_version_flags() {
        let h = header();
        assert_eq!(&h[..8], b"TCTXSEG1");
        assert_eq!(u32_at(&h, 8), 1);
        assert_eq!(u32_at(&h, 12), 0);
    }

    #[test]
    fn a_torn_last_frame_ends_the_scan() {
        let seg = segment(&[b"one", b"two"]);
        let whole = scan(&seg);
        for cut in [
            seg.len() - 1,
            seg.len() - 5,
            whole.frames[1].offset as usize + 3,
        ] {
            let s = scan(&seg[..cut]);
            assert_eq!(s.frames.len(), 1, "cut at {cut}");
            assert_eq!(s.valid_end, whole.frames[1].offset);
        }
    }

    #[test]
    fn a_bad_crc_ends_the_scan() {
        let mut seg = segment(&[b"one", b"two"]);
        let last = seg.len() - 1;
        seg[last] ^= 0xff;
        let s = scan(&seg);
        assert_eq!(s.frames.len(), 1);
        assert!(body_at(&seg, s.valid_end, 3).is_err());
    }

    #[test]
    fn an_oversized_length_ends_the_scan() {
        let mut seg = header().to_vec();
        seg.extend_from_slice(&((MAX_BODY as u32) + 1).to_le_bytes());
        seg.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(scan(&seg).valid_end, HEADER_LEN);
    }

    #[test]
    fn a_torn_or_foreign_header_trusts_nothing() {
        let seg = segment(&[b"one"]);
        assert_eq!(scan(&seg[..5]).valid_end, 0);
        let mut foreign = seg.clone();
        foreign[0] = b'X';
        assert_eq!(scan(&foreign).valid_end, 0);
        assert!(scan(&foreign).frames.is_empty());
    }

    #[test]
    fn body_at_refuses_a_wrong_length() {
        let seg = segment(&[b"one"]);
        assert!(matches!(
            body_at(&seg, HEADER_LEN, 2),
            Err(ContextError::Corrupt(_))
        ));
    }
}
