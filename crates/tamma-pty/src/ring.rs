//! Bounded terminal scrollback.
//!
//! Raw terminal bytes are kept in a byte ring addressed by **absolute, monotonic offsets**: the
//! first byte the PTY ever produced is offset 0 and offsets are never reused within an epoch.
//! The ring retains at most `max_lines` LF-delimited lines and at most `max_bytes` bytes. Trims
//! prefer complete-line boundaries; when one overlong line exceeds the byte bound it is cut at
//! the byte limit and the retained head is flagged as a partial line.
//!
//! Reads never split a multi-byte UTF-8 sequence at the end of a bounded page, and a reader that
//! starts fresh (or is reset) skips orphan continuation bytes at the start and is told to reset
//! its decoder.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_LINES: usize = 5_000;
pub const DEFAULT_MAX_BYTES: usize = 8 * 1024 * 1024;

/// A bounded byte ring with exact retained-offset accounting.
#[derive(Debug, Clone)]
pub struct RingBuffer {
    data: VecDeque<u8>,
    /// Absolute offset of `data[0]` (the retained-from offset).
    start: u64,
    /// Absolute offsets of every retained LF byte, ascending.
    newlines: VecDeque<u64>,
    max_lines: usize,
    max_bytes: usize,
    /// The retained data begins in the middle of a line.
    partial_head: bool,
}

/// A slice of retained output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slice {
    pub from: u64,
    pub to: u64,
    pub data: Vec<u8>,
    /// More retained bytes follow `to`.
    pub more: bool,
    /// Bytes skipped at the start to land on a UTF-8 character boundary.
    pub skipped_leading: usize,
}

/// Why a cursor could not be honoured as-is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetReason {
    /// The cursor's bytes were trimmed out of the ring.
    Expired,
    /// The cursor belongs to another PTY epoch (another process instance).
    WrongEpoch,
    /// The cursor is beyond the head.
    Ahead,
}

impl RingBuffer {
    pub fn new(max_lines: usize, max_bytes: usize) -> Self {
        RingBuffer {
            data: VecDeque::new(),
            start: 0,
            newlines: VecDeque::new(),
            max_lines: max_lines.max(1),
            max_bytes: max_bytes.max(1),
            partial_head: false,
        }
    }

    /// Absolute offset one past the newest byte.
    pub fn head(&self) -> u64 {
        self.start + self.data.len() as u64
    }

    /// Absolute offset of the oldest retained byte.
    pub fn retained_from(&self) -> u64 {
        self.start
    }

    pub fn retained_bytes(&self) -> usize {
        self.data.len()
    }

    /// Complete LF-terminated lines retained.
    pub fn retained_lines(&self) -> usize {
        self.newlines.len()
    }

    pub fn partial_head(&self) -> bool {
        self.partial_head
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let base = self.head();
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                self.newlines.push_back(base + i as u64);
            }
        }
        self.data.extend(bytes);
        self.trim();
    }

    fn trim(&mut self) {
        if self.newlines.len() > self.max_lines {
            let excess = self.newlines.len() - self.max_lines;
            let cut = self.newlines[excess - 1] + 1;
            self.drop_to(cut, false);
        }
        if self.data.len() > self.max_bytes {
            let min_start = self.head() - self.max_bytes as u64;
            // Prefer the first line boundary at or after `min_start`, unless that would throw
            // away more than half the budget; otherwise cut the overlong line at the byte limit.
            let boundary = self
                .newlines
                .iter()
                .map(|nl| nl + 1)
                .find(|b| *b >= min_start);
            match boundary {
                Some(b) if b - min_start <= (self.max_bytes / 2) as u64 => self.drop_to(b, false),
                _ => self.drop_to(min_start, true),
            }
        }
    }

    fn drop_to(&mut self, new_start: u64, partial: bool) {
        let n = (new_start - self.start) as usize;
        self.data.drain(..n.min(self.data.len()));
        self.start = new_start;
        while self.newlines.front().is_some_and(|nl| *nl < new_start) {
            self.newlines.pop_front();
        }
        self.partial_head = partial;
    }

    /// Reads up to `max` bytes starting at absolute offset `from` (clamped into the retained
    /// range). With `align_start`, leading UTF-8 continuation bytes are skipped.
    pub fn read(&self, from: u64, max: usize, align_start: bool) -> Slice {
        let from = from.clamp(self.start, self.head());
        let mut begin = (from - self.start) as usize;
        let mut skipped = 0;
        if align_start {
            while skipped < 3 && begin < self.data.len() && is_continuation(self.data[begin]) {
                begin += 1;
                skipped += 1;
            }
        }
        let available = self.data.len() - begin;
        let mut len = available.min(max.max(1));
        let more = len < available;
        if more {
            len = utf8_safe_len(&self.data, begin, len);
        }
        let data: Vec<u8> = self.data.range(begin..begin + len).copied().collect();
        Slice {
            from: self.start + begin as u64,
            to: self.start + (begin + len) as u64,
            data,
            more,
            skipped_leading: skipped,
        }
    }
}

fn is_continuation(b: u8) -> bool {
    b & 0b1100_0000 == 0b1000_0000
}

/// Shortens `len` so `data[begin..begin+len]` does not end inside a multi-byte sequence. Never
/// returns 0 when `len > 0` (a pathological page is returned as-is rather than stalling).
fn utf8_safe_len(data: &VecDeque<u8>, begin: usize, len: usize) -> usize {
    let end = begin + len;
    // Walk back over at most 3 continuation bytes to the sequence's lead byte.
    let mut i = end;
    let mut back = 0;
    while i > begin && back < 4 {
        i -= 1;
        back += 1;
        let b = data[i];
        if !is_continuation(b) {
            let need = match b {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            if back < need && i > begin {
                return i - begin;
            }
            return len;
        }
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_lines_exactly() {
        let mut r = RingBuffer::new(5_000, DEFAULT_MAX_BYTES);
        let mut total = 0u64;
        let mut first_len = 0;
        for i in 0..5_001 {
            let line = format!("line {i}\n");
            if i == 0 {
                first_len = line.len() as u64;
            }
            total += line.len() as u64;
            r.push(line.as_bytes());
        }
        assert_eq!(r.retained_lines(), 5_000);
        assert_eq!(r.retained_from(), first_len);
        assert_eq!(r.head(), total);
        assert!(!r.partial_head());
        let s = r.read(0, 16, false);
        assert_eq!(
            s.from, first_len,
            "expired offsets clamp to the retained start"
        );
        assert!(s.data.starts_with(b"line 1\n"));
    }

    #[test]
    fn bounds_bytes_and_cuts_overlong_line() {
        let mut r = RingBuffer::new(5_000, DEFAULT_MAX_BYTES);
        r.push(&vec![b'x'; DEFAULT_MAX_BYTES + 1]);
        assert_eq!(r.retained_bytes(), DEFAULT_MAX_BYTES);
        assert_eq!(r.retained_from(), 1);
        assert_eq!(r.head(), DEFAULT_MAX_BYTES as u64 + 1);
        assert!(r.partial_head());
        // A following newline-terminated burst trims on a line boundary again.
        let mut r2 = RingBuffer::new(5_000, 100);
        for _ in 0..30 {
            r2.push(b"0123456789\n");
        }
        assert!(r2.retained_bytes() <= 100);
        assert_eq!(r2.retained_from() % 11, 0, "trimmed on a line boundary");
        assert!(!r2.partial_head());
    }

    #[test]
    fn utf8_split_input_and_bounded_reads_do_not_split_characters() {
        let mut r = RingBuffer::new(10, 1024);
        let text = "aé€😀z".as_bytes();
        for b in text {
            r.push(&[*b]);
        }
        // With a page of at least 4 bytes, every page boundary falls on a character boundary.
        let mut off = 0;
        let mut out = Vec::new();
        while off < r.head() {
            let s = r.read(off, 4, false);
            assert!(std::str::from_utf8(&s.data).is_ok(), "{:?}", s.data);
            out.extend_from_slice(&s.data);
            off = s.to;
        }
        assert_eq!(out, text);
        // A fresh reader starting mid-character skips the orphan continuation bytes.
        let s = r.read(2, 64, true);
        assert_eq!(s.skipped_leading, 1);
        assert_eq!(s.data, "€😀z".as_bytes());
        // Overlong cut through a multi-byte character does not panic.
        let mut tiny = RingBuffer::new(10, 3);
        tiny.push("😀😀".as_bytes());
        let s = tiny.read(0, 64, true);
        assert!(s.skipped_leading <= 3);
    }
}
