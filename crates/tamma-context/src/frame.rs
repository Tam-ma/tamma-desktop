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

/// The body length of a whole, valid frame at `pos`: its CRC matches, and its body is not empty
/// and starts as a JSON object, as every record does. The CRC of nothing is 0, so without these
/// rules any run of zero bytes, the usual leftover of a file extended but never written, would
/// read as empty frames.
fn frame_at(bytes: &[u8], pos: usize) -> Option<u32> {
    let head_end = pos + FRAME_HEAD as usize;
    if bytes.get(head_end) != Some(&b'{') {
        return None;
    }
    let len = u32_at(bytes, pos);
    if len == 0 {
        // The `{` above belongs to whatever follows, not to this frame.
        return None;
    }
    let end = head_end + len as usize;
    let whole = len as usize <= MAX_BODY && bytes.len() >= end;
    (whole && crc32fast::hash(&bytes[head_end..end]) == u32_at(bytes, pos + 4)).then_some(len)
}

/// The first valid frame at or after `from`. Finds where frames resume after a damaged one,
/// whose own length cannot be trusted.
fn next_frame(bytes: &[u8], from: usize) -> Option<usize> {
    (from..bytes.len()).find(|&p| frame_at(bytes, p).is_some())
}

/// The version a segment's header names, when it is newer than this build reads. Such a file
/// was written by a newer Tamma and is never rewritten here. A damaged version field looks the
/// same: any flip in bytes 9-11, or in byte 8 other than its lowest bit, names a version above 1.
pub fn newer_version(bytes: &[u8]) -> Option<u32> {
    (bytes.len() >= HEADER_LEN as usize && bytes[..8] == MAGIC[..])
        .then(|| u32_at(bytes, 8))
        .filter(|v| *v > VERSION)
}

/// Whether what follows `valid_end` is a torn tail, a write that never finished: a header
/// shorter than 16 bytes that is a prefix of the real one, or anything after the last whole
/// frame (a cut frame, zero fill, a damaged length) with no valid frame anywhere after it.
/// Bytes followed by a whole frame are damage in the middle, not a tail.
pub fn torn_tail(bytes: &[u8], valid_end: u64) -> bool {
    let at = valid_end as usize;
    if at == 0 {
        return bytes.len() < HEADER_LEN as usize && header().starts_with(bytes);
    }
    next_frame(bytes, at + 1).is_none()
}

/// Whether a tail is zero fill: a file extended but never written. It holds no record bytes.
pub fn zero_fill(tail: &[u8]) -> bool {
    tail.iter().all(|b| *b == 0)
}

/// Whether a tail is shaped like one frame cut short: a frame head cut short, or a length that
/// fits and reaches past the end of the file. A damaged length can take this shape too, so it
/// only says what a torn write looks like, not that the tail is one.
pub fn one_cut_frame(tail: &[u8]) -> bool {
    if tail.len() < FRAME_HEAD as usize {
        return true;
    }
    let len = u32_at(tail, 0) as usize;
    len <= MAX_BODY && tail.len() < FRAME_HEAD as usize + len
}

/// Every whole frame of a damaged segment. Past a bad frame it searches for the next valid one.
/// A damaged header is no reason to give up: the frames after it are checked on their own.
pub fn salvage(bytes: &[u8]) -> Vec<Frame> {
    if bytes.len() < HEADER_LEN as usize {
        return Vec::new();
    }
    let mut frames = Vec::new();
    let mut pos = HEADER_LEN as usize;
    loop {
        if let Some(len) = frame_at(bytes, pos) {
            frames.push(Frame {
                offset: pos as u64,
                len,
            });
            pos += FRAME_HEAD as usize + len as usize;
        } else if let Some(next) = next_frame(bytes, pos + 1) {
            pos = next;
        } else {
            return frames;
        }
    }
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

    const RECORDS: [&[u8]; 4] = [b"{\"a\":1}", b"{\"b\":2}", b"{\"c\":3}", b"{\"d\":4}"];

    fn segment(bodies: &[&[u8]]) -> Vec<u8> {
        let mut seg = header().to_vec();
        for b in bodies {
            seg.extend(encode(b));
        }
        seg
    }

    #[test]
    fn frames_round_trip() {
        let seg = segment(&[b"{\"a\":1}", b"{}", b"{\"b\":2}"]);
        let scan = scan(&seg);
        assert_eq!(scan.valid_end, seg.len() as u64);
        assert_eq!(scan.frames.len(), 3);
        assert_eq!(scan.frames[0].offset, HEADER_LEN);
        let bodies: Vec<&[u8]> = scan
            .frames
            .iter()
            .map(|f| body_at(&seg, f.offset, f.len).unwrap())
            .collect();
        assert_eq!(bodies, vec![&b"{\"a\":1}"[..], b"{}", b"{\"b\":2}"]);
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
        let seg = segment(&RECORDS[..2]);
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
        let mut seg = segment(&RECORDS[..2]);
        let last = seg.len() - 1;
        seg[last] ^= 0xff;
        let s = scan(&seg);
        assert_eq!(s.frames.len(), 1);
        assert!(body_at(&seg, s.valid_end, RECORDS[1].len() as u32).is_err());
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
        let seg = segment(&RECORDS[..1]);
        assert_eq!(scan(&seg[..5]).valid_end, 0);
        let mut foreign = seg.clone();
        foreign[0] = b'X';
        assert_eq!(scan(&foreign).valid_end, 0);
        assert!(scan(&foreign).frames.is_empty());
    }

    #[test]
    fn a_torn_tail_is_told_from_damage_in_the_middle() {
        let seg = segment(&RECORDS[..3]);
        let frames = scan(&seg).frames;
        // Cut short anywhere in the last frame, or inside a frame head: torn.
        for cut in [seg.len() - 1, frames[2].offset as usize + 3] {
            let s = scan(&seg[..cut]);
            assert!(torn_tail(&seg[..cut], s.valid_end), "cut at {cut}");
        }
        // The last frame whole but with a bad CRC: still a tail.
        let mut last_bad = seg.clone();
        let end = last_bad.len() - 1;
        last_bad[end] ^= 1;
        assert!(torn_tail(&last_bad, scan(&last_bad).valid_end));
        // A bad CRC with whole frames after it: damage.
        let mut mid = seg.clone();
        mid[frames[0].offset as usize + 8] ^= 1;
        assert!(!torn_tail(&mid, scan(&mid).valid_end));
        // A middle length whose high byte flipped reaches past the end, but whole frames
        // follow it: damage, not a tail.
        for byte in [2, 3] {
            let mut long = seg.clone();
            long[frames[1].offset as usize + byte] ^= 0x01;
            let s = scan(&long);
            assert_eq!(s.valid_end, frames[1].offset);
            assert!(!torn_tail(&long, s.valid_end), "length byte {byte}");
        }
        // Headers: a torn prefix is a tail; anything foreign is not.
        assert!(torn_tail(&seg[..5], 0));
        assert!(!torn_tail(b"XYZ", 0));
        assert!(!torn_tail(&[b'X'; 40], 0));
    }

    #[test]
    fn salvage_finds_the_next_frame_past_any_damage() {
        let seg = segment(&RECORDS);
        let frames = scan(&seg).frames;
        let offsets =
            |bytes: &[u8]| -> Vec<u64> { salvage(bytes).iter().map(|f| f.offset).collect() };
        let mut bad = seg.clone();
        bad[frames[1].offset as usize + 8] ^= 1; // a middle body
        let last = bad.len() - 1;
        bad[last] ^= 1; // the last body
        assert_eq!(offsets(&bad), vec![frames[0].offset, frames[2].offset]);

        // A damaged length: its own hop leads nowhere, the search finds the next frame.
        let mut lost = seg.clone();
        lost[frames[1].offset as usize + 3] ^= 0x40;
        assert_eq!(
            offsets(&lost),
            vec![frames[0].offset, frames[2].offset, frames[3].offset]
        );
        assert!(salvage(b"not a segment at all").is_empty());
        assert!(salvage(&seg[..10]).is_empty());

        // Any header byte flipped: every frame is still found.
        for byte in 0..HEADER_LEN as usize {
            let mut head = seg.clone();
            head[byte] ^= 0x01;
            assert_eq!(scan(&head).valid_end, 0);
            assert_eq!(offsets(&head), offsets(&seg), "header byte {byte}");
        }
    }

    #[test]
    fn a_frame_that_is_not_a_record_is_never_whole() {
        // Zero fill: length 0, CRC 0, which is the CRC of nothing.
        let mut zeros = segment(&RECORDS[..2]);
        let whole = zeros.len() as u64;
        zeros.extend([0u8; 40]);
        let s = scan(&zeros);
        assert_eq!((s.frames.len(), s.valid_end), (2, whole));
        assert!(torn_tail(&zeros, s.valid_end));
        // A body with a matching CRC that does not start a JSON object.
        let mut text = header().to_vec();
        text.extend(encode(b"one"));
        assert_eq!(scan(&text).valid_end, HEADER_LEN);
        // Zero fill in the middle: the frame after it is found, so it is damage, not a tail.
        let mut mid = segment(&RECORDS[..1]);
        mid.extend([0u8; 40]);
        let at = mid.len() as u64;
        mid.extend(encode(RECORDS[1]));
        assert!(!torn_tail(&mid, scan(&mid).valid_end));
        let kept: Vec<u64> = salvage(&mid).iter().map(|f| f.offset).collect();
        assert_eq!(kept, vec![HEADER_LEN, at]);
    }

    #[test]
    fn an_empty_frame_is_never_whole_whatever_follows_it() {
        // Zero fill, then a frame whose length's low byte is `{`: the zeros read as a frame
        // of length 0 and CRC 0 whose next byte is `{`.
        let body = format!("{{\"t\":\"{}\"}}", "x".repeat(0x7B - 8));
        assert_eq!(body.len() & 0xff, 0x7B);
        let mut seg = segment(&RECORDS[..1]);
        let zeros_at = seg.len() as u64;
        seg.extend([0u8; 8]);
        let at = seg.len() as u64;
        seg.extend(encode(body.as_bytes()));
        let s = scan(&seg);
        assert_eq!(s.valid_end, zeros_at);
        assert!(!torn_tail(&seg, s.valid_end));
        let kept: Vec<u64> = salvage(&seg).iter().map(|f| f.offset).collect();
        assert_eq!(kept, vec![HEADER_LEN, at]);
    }

    #[test]
    fn tails_are_told_apart_by_shape() {
        let frame = encode(RECORDS[0]);
        assert!(zero_fill(&[0u8; 4096]));
        assert!(!zero_fill(&frame[..5]));
        assert!(one_cut_frame(&frame[..5]));
        assert!(one_cut_frame(&frame[..frame.len() - 1]));
        // Whole length, bad CRC: not a cut frame.
        let mut bad = frame.clone();
        bad[FRAME_HEAD as usize] ^= 1;
        assert!(!one_cut_frame(&bad));
        // Two frames' worth, or garbage whose length is out of range.
        let two = [bad.clone(), bad].concat();
        assert!(!one_cut_frame(&two));
        assert!(!one_cut_frame(&[b'x'; 1000]));
        let mut over = vec![0u8; 16];
        over[..4].copy_from_slice(&((MAX_BODY as u32) + 1).to_le_bytes());
        over[8] = 1;
        assert!(!one_cut_frame(&over));
    }

    #[test]
    fn only_a_newer_version_is_reported() {
        let seg = segment(&RECORDS[..1]);
        assert_eq!(newer_version(&seg), None);
        let mut newer = seg.clone();
        newer[8] = 2;
        assert_eq!(newer_version(&newer), Some(2));
        let mut older = seg.clone();
        older[8] = 0;
        assert_eq!(newer_version(&older), None);
        let mut foreign = newer.clone();
        foreign[0] = b'X';
        assert_eq!(newer_version(&foreign), None);
        assert_eq!(newer_version(&newer[..10]), None);
    }

    #[test]
    fn body_at_refuses_a_wrong_length() {
        let seg = segment(&RECORDS[..1]);
        assert!(matches!(
            body_at(&seg, HEADER_LEN, 2),
            Err(ContextError::Corrupt(_))
        ));
    }
}
