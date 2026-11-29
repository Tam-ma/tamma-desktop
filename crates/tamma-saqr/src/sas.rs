//! The four-character short authentication string (MOBILE-REMOTE §2.3, UX §2.2).
//!
//! Byte-for-byte the derivation in `@tamma/saqr-protocol` (`sas.ts`): SHA-256 over the
//! newline-joined canonical transcript, top 20 bits, rendered in Crockford base32 (no I, L, O,
//! U). A key substitution anywhere in the transcript yields a different code on each screen.
//! Pinned by the shared cross-language vectors.

use subtle::ConstantTimeEq;

use crate::util::sha256;

pub const SAS_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const SAS_LENGTH: usize = 4;

/// Everything both endpoints bind into the code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SasTranscript<'a> {
    pub host_signing_fingerprint: &'a str,
    pub host_noise_fingerprint: &'a str,
    /// RFC 7638 thumbprint of the phone's DPoP key.
    pub device_jkt: &'a str,
    pub device_noise_fingerprint: &'a str,
    pub invitation: &'a str,
    pub nonce: &'a str,
}

impl SasTranscript<'_> {
    pub fn canonical(&self) -> String {
        [
            "tamma-sas/v1",
            self.host_signing_fingerprint,
            self.host_noise_fingerprint,
            self.device_jkt,
            self.device_noise_fingerprint,
            self.invitation,
            self.nonce,
        ]
        .join("\n")
    }
}

/// Derives the 4-character code.
pub fn derive_sas(t: &SasTranscript<'_>) -> String {
    let d = sha256(t.canonical().as_bytes());
    let bits = ((u32::from(d[0]) << 16) | (u32::from(d[1]) << 8) | u32::from(d[2])) >> 4;
    (0..SAS_LENGTH)
        .rev()
        .map(|i| char::from(SAS_ALPHABET[((bits >> (i * 5)) & 31) as usize]))
        .collect()
}

/// Crockford decoding of typed input: case-folded, separators dropped, O→0, I/L→1.
pub fn normalize_sas(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect()
}

/// Constant-time comparison of the expected code with typed input.
pub fn sas_matches(expected: &str, typed: &str) -> bool {
    let a = normalize_sas(expected);
    let b = normalize_sas(typed);
    a.len() == SAS_LENGTH && b.len() == SAS_LENGTH && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transcript(nonce: &str) -> SasTranscript<'_> {
        SasTranscript {
            host_signing_fingerprint: "h",
            host_noise_fingerprint: "n",
            device_jkt: "j",
            device_noise_fingerprint: "d",
            invitation: "i",
            nonce,
        }
    }

    #[test]
    fn sas_is_four_crockford_chars_and_transcript_sensitive() {
        let a = derive_sas(&transcript(&crate::util::random_id::<16>()));
        assert_eq!(a.len(), 4);
        assert!(a.bytes().all(|b| SAS_ALPHABET.contains(&b)));
        let codes: std::collections::HashSet<String> = (0..64)
            .map(|i| derive_sas(&transcript(&format!("n{i}"))))
            .collect();
        assert!(
            codes.len() > 60,
            "derivation should spread across the code space"
        );
    }

    #[test]
    fn typed_entry_tolerates_crockford_confusables() {
        assert!(sas_matches("10K0", "lok o"));
        assert!(sas_matches("1Z2X", "i-z2x"));
        assert!(!sas_matches("1Z2X", "1Z2Y"));
        assert!(!sas_matches("1Z2X", "1Z2"));
    }
}
