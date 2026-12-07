//! Identifiers and randomness.

use crate::error::{LawhError, Result};

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// `N` bytes from the operating system CSPRNG.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    if getrandom::getrandom(&mut out).is_err() {
        // The OS RNG is unavailable: fail closed instead of issuing predictable material.
        panic!("operating system randomness unavailable");
    }
    out
}

/// A ULID (48-bit millisecond timestamp + 80 random bits, Crockford base32, 26 chars).
pub fn ulid(now_ms: i64) -> String {
    let ts = u128::try_from(now_ms.max(0)).unwrap_or(0) & ((1u128 << 48) - 1);
    let rand = random_bytes::<10>();
    let mut value = ts << 80;
    for (i, b) in rand.iter().enumerate() {
        value |= u128::from(*b) << (8 * (9 - i));
    }
    let mut out = [0u8; 26];
    for (i, slot) in out.iter_mut().enumerate() {
        let shift = 5 * (25 - i);
        let idx = usize::try_from((value >> shift) & 0x1f).unwrap_or(0);
        *slot = CROCKFORD[idx];
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A UUIDv7 string (48-bit ms timestamp, version 7, RFC 4122 variant, 74 random bits) —
/// usable downstream as an idempotent store command id.
pub fn uuid_v7(now_ms: i64) -> String {
    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0) & ((1u64 << 48) - 1);
    let mut b = random_bytes::<16>();
    b[..6].copy_from_slice(&ts.to_be_bytes()[2..]);
    b[6] = (b[6] & 0x0f) | 0x70;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// `true` for a canonical 26-character ULID.
pub fn is_ulid(s: &str) -> bool {
    s.len() == 26
        && matches!(s.as_bytes()[0], b'0'..=b'7')
        && s.bytes().all(|b| CROCKFORD.contains(&b))
}

/// A prefixed opaque id: `<prefix>_<ulid>` (lowercase).
pub fn new_id(prefix: &str, now_ms: i64) -> String {
    format!("{prefix}_{}", ulid(now_ms).to_ascii_lowercase())
}

/// Lowercase alphanumeric short code of `len` characters (tenant short, connect codes).
pub fn short_code(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstvwxyz23456789";
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for b in random_bytes::<16>() {
            // Rejection sampling keeps the distribution uniform.
            let limit = 256 - (256 % ALPHABET.len());
            if usize::from(b) < limit && out.len() < len {
                out.push(char::from(ALPHABET[usize::from(b) % ALPHABET.len()]));
            }
        }
    }
    out
}

/// Validates an identifier coming from a caller: `[a-z0-9_-]{1,64}`.
pub fn check_id(field: &str, value: &str) -> Result<()> {
    let ok = !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(LawhError::invalid(format!(
            "{field} must match [a-z0-9_-]{{1,64}}"
        )))
    }
}

/// Validates a slug: `[a-z0-9][a-z0-9-]{0,63}`.
pub fn check_slug(field: &str, value: &str) -> Result<()> {
    let ok = !value.is_empty()
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(LawhError::invalid(format!(
            "{field} must be a lowercase slug"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulids_are_canonical_and_time_ordered() {
        let a = ulid(1_000);
        let b = ulid(2_000);
        assert!(is_ulid(&a) && is_ulid(&b));
        assert!(a < b);
        assert_ne!(ulid(1_000), ulid(1_000));
        let u = uuid_v7(1_000);
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "7");
    }

    #[test]
    fn canonical_ulids_fit_in_128_bits() {
        assert!(is_ulid("7ZZZZZZZZZZZZZZZZZZZZZZZZZ"));
        assert!(!is_ulid("80000000000000000000000000"));
        assert!(!is_ulid("A0000000000000000000000000"));
    }

    #[test]
    fn short_codes_use_the_unambiguous_alphabet() {
        let c = short_code(8);
        assert_eq!(c.len(), 8);
        assert!(!c.contains('0') && !c.contains('o') && !c.contains('l'));
    }
}
