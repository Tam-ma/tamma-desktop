//! Application frames over Noise records (MOBILE-REMOTE §3).
//!
//! * Each Noise transport message stays within the 65,535-byte limit (≤ 65,519 plaintext).
//! * An application frame (≤ 1 MiB, enforced independently of record overhead) is split into
//!   records whose **encrypted** plaintext starts with a one-byte flag (`0x00` more, `0x01`
//!   final). The flag is read only after the record authenticates — authenticate before parse.
//! * Reassembly is per connection, bounded in bytes and time; any failure is fatal to the
//!   connection (never skipped).
//!
//! On a byte stream (or RPC string) records travel as `u16be length ‖ ciphertext`.

use crate::error::{codes, Result, SaqrError};
use crate::noise::{Transport, MAX_MESSAGE_LEN, TAG_LEN};

/// Application frame cap (independent of record overhead).
pub const MAX_APP_FRAME: usize = 1024 * 1024;
/// Largest chunk carried by one record (record plaintext minus the flag byte).
pub const MAX_CHUNK: usize = MAX_MESSAGE_LEN - TAG_LEN - 1;
/// Default reassembly timeout.
pub const DEFAULT_REASSEMBLY_TIMEOUT_MS: u64 = 30_000;

const FLAG_MORE: u8 = 0x00;
const FLAG_FINAL: u8 = 0x01;

fn too_large() -> SaqrError {
    SaqrError::invalid(codes::FRAME_TOO_LARGE, "application frame exceeds 1 MiB")
}

/// Encrypts one application frame into records.
pub fn seal_frame(transport: &mut Transport, frame: &[u8]) -> Result<Vec<Vec<u8>>> {
    if frame.len() > MAX_APP_FRAME {
        return Err(too_large());
    }
    let mut records = Vec::with_capacity(frame.len() / MAX_CHUNK + 1);
    let mut chunks = frame.chunks(MAX_CHUNK).peekable();
    if chunks.peek().is_none() {
        return Ok(vec![transport.encrypt(&[FLAG_FINAL])?]);
    }
    while let Some(chunk) = chunks.next() {
        let flag = if chunks.peek().is_some() {
            FLAG_MORE
        } else {
            FLAG_FINAL
        };
        let mut plain = Vec::with_capacity(chunk.len() + 1);
        plain.push(flag);
        plain.extend_from_slice(chunk);
        records.push(transport.encrypt(&plain)?);
    }
    Ok(records)
}

/// Bounded per-connection reassembly.
#[derive(Debug)]
pub struct Reassembler {
    buf: Vec<u8>,
    started_ms: Option<u64>,
    timeout_ms: u64,
}

impl Reassembler {
    pub fn new(timeout_ms: u64) -> Self {
        Reassembler {
            buf: Vec::new(),
            started_ms: None,
            timeout_ms,
        }
    }

    /// Authenticates one record and returns a complete frame when the final record arrives.
    pub fn push(
        &mut self,
        transport: &mut Transport,
        record: &[u8],
        now_ms: u64,
    ) -> Result<Option<Vec<u8>>> {
        if let Some(start) = self.started_ms {
            if now_ms.saturating_sub(start) > self.timeout_ms {
                return Err(SaqrError::invalid(
                    codes::FRAME_TIMEOUT,
                    "frame reassembly timed out",
                ));
            }
        }
        let plain = transport.decrypt(record)?; // authenticate before parsing anything
        let (&flag, chunk) = plain
            .split_first()
            .ok_or_else(|| SaqrError::invalid(codes::FRAME_MALFORMED, "empty record"))?;
        if flag != FLAG_MORE && flag != FLAG_FINAL {
            return Err(SaqrError::invalid(
                codes::FRAME_MALFORMED,
                "unknown record flag",
            ));
        }
        if self.buf.len() + chunk.len() > MAX_APP_FRAME {
            return Err(too_large());
        }
        self.started_ms.get_or_insert(now_ms);
        self.buf.extend_from_slice(chunk);
        if flag == FLAG_FINAL {
            self.started_ms = None;
            return Ok(Some(std::mem::take(&mut self.buf)));
        }
        Ok(None)
    }
}

/// `u16be length ‖ record` concatenation.
pub fn encode_records(records: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(records.iter().map(|r| r.len() + 2).sum());
    for r in records {
        out.extend_from_slice(&u16::try_from(r.len()).unwrap_or(u16::MAX).to_be_bytes());
        out.extend_from_slice(r);
    }
    out
}

/// Splits a `u16be length ‖ record` stream (bounded by the 1 MiB frame plus record overhead).
pub fn split_records(bytes: &[u8]) -> Result<Vec<&[u8]>> {
    let malformed = || SaqrError::invalid(codes::FRAME_MALFORMED, "record stream is malformed");
    let max_records = MAX_APP_FRAME / MAX_CHUNK + 2;
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        if rest.len() < 2 || out.len() >= max_records {
            return Err(malformed());
        }
        let len = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
        let record = rest.get(2..2 + len).ok_or_else(malformed)?;
        out.push(record);
        rest = &rest[2 + len..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::noise::{prologue, Initiator, Responder};
    use crate::util::random_bytes;
    use x25519_dalek::{PublicKey, StaticSecret};

    fn pair() -> (Transport, Transport) {
        let host = StaticSecret::from(random_bytes::<32>());
        let device = StaticSecret::from(random_bytes::<32>());
        let p = prologue("host_0123456789abcdef");
        let mut i = Initiator::new(&device, PublicKey::from(&host).to_bytes(), &p);
        let mut r = Responder::new(&host, &p);
        let m1 = i.write_message1(&[]).unwrap();
        r.read_message1(&m1).unwrap();
        let (m2, rt) = r.write_message2(&[]).unwrap();
        let (_, it) = i.read_message2(&m2).unwrap();
        (it, rt)
    }

    #[test]
    fn large_frames_split_and_reassemble_within_limits() {
        let (mut a, mut b) = pair();
        let frame: Vec<u8> = (0..MAX_APP_FRAME).map(|i| (i % 251) as u8).collect();
        let records = seal_frame(&mut a, &frame).unwrap();
        assert!(records.len() > 1);
        assert!(records.iter().all(|r| r.len() <= MAX_MESSAGE_LEN));
        let wire = encode_records(&records);
        let mut re = Reassembler::new(DEFAULT_REASSEMBLY_TIMEOUT_MS);
        let mut out = None;
        for r in split_records(&wire).unwrap() {
            out = re.push(&mut b, r, 0).unwrap();
        }
        assert_eq!(out.as_deref(), Some(frame.as_slice()));
        assert_eq!(
            seal_frame(&mut a, &vec![0u8; MAX_APP_FRAME + 1])
                .map(|_| ())
                .map_err(|e| e.code),
            Err(codes::FRAME_TOO_LARGE)
        );
        // Empty frames are a single final record.
        let empty = seal_frame(&mut a, &[]).unwrap();
        assert_eq!(re.push(&mut b, &empty[0], 0).unwrap(), Some(Vec::new()));
    }

    #[test]
    fn garbled_records_and_stalls_fail_closed() {
        let (mut a, mut b) = pair();
        let empty = a.encrypt(&[]).unwrap();
        assert_eq!(
            Reassembler::new(1000)
                .push(&mut b, &empty, 0)
                .unwrap_err()
                .code,
            codes::FRAME_MALFORMED
        );
        let mut records = seal_frame(&mut a, &[7u8; 10]).unwrap();
        records[0][0] ^= 0xff;
        let mut re = Reassembler::new(1_000);
        assert_eq!(
            re.push(&mut b, &records[0], 0).map_err(|e| e.code),
            Err(codes::NOISE_DECRYPT)
        );

        let (mut a, mut b) = pair();
        let frame = vec![1u8; MAX_CHUNK * 2];
        let records = seal_frame(&mut a, &frame).unwrap();
        let mut re = Reassembler::new(1_000);
        assert_eq!(re.push(&mut b, &records[0], 0).unwrap(), None);
        assert_eq!(
            re.push(&mut b, &records[1], 5_000).map_err(|e| e.code),
            Err(codes::FRAME_TIMEOUT)
        );
        assert_eq!(
            split_records(&[0, 9, 1]).map_err(|e| e.code),
            Err(codes::FRAME_MALFORMED)
        );
    }
}
