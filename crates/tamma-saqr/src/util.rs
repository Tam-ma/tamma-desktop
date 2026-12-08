//! Small encoding and randomness helpers shared across modules.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use crate::error::{codes, Result, SaqrError};

/// Unpadded base64url (RFC 4648 §5).
pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes unpadded base64url; anything else is `None`.
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s.as_bytes()).ok()
}

/// Decodes a base64url field into exactly `N` bytes.
pub fn b64url_array<const N: usize>(s: &str) -> Option<[u8; N]> {
    b64url_decode(s)?.try_into().ok()
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// The key fingerprint used in QR codes and SAS transcripts: `b64url(SHA-256(raw public key))`
/// (43 characters).
pub fn fingerprint(public_key: &[u8]) -> String {
    b64url(&sha256(public_key))
}

/// CSPRNG bytes from the operating system.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    // The OS RNG failing is unrecoverable for a key-generating component.
    #[allow(clippy::expect_used)]
    getrandom::getrandom(&mut out).expect("operating system RNG unavailable");
    out
}

/// A random opaque base64url identifier of `N` bytes.
pub fn random_id<const N: usize>() -> String {
    b64url(&random_bytes::<N>())
}

/// `true` when every byte is in the opaque-handle alphabet `[A-Za-z0-9_-]`.
pub fn is_handle(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Current Unix time in milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub(crate) fn bad_params(message: impl Into<String>) -> SaqrError {
    SaqrError::invalid(codes::INVALID_PARAMS, message)
}

pub(crate) fn str_param<'a>(v: &'a serde_json::Value, field: &str) -> Result<&'a str> {
    v.get(field)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| bad_params(format!("`{field}` must be a string")))
}

pub(crate) fn opt_str_param<'a>(v: &'a serde_json::Value, field: &str) -> Option<&'a str> {
    v.get(field).and_then(serde_json::Value::as_str)
}

pub(crate) fn bool_param(v: &serde_json::Value, field: &str) -> bool {
    v.get(field)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

pub(crate) fn bytes_param(v: &serde_json::Value, field: &str) -> Result<Vec<u8>> {
    b64url_decode(str_param(v, field)?)
        .ok_or_else(|| bad_params(format!("`{field}` must be base64url")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_43_chars_and_handles_validate() {
        assert_eq!(fingerprint(&[7u8; 32]).len(), 43);
        assert!(is_handle("abc_DEF-123", 4, 64));
        assert!(!is_handle("abc def", 1, 64));
        assert!(!is_handle("abc", 4, 64));
        assert_eq!(b64url_decode("AQID"), Some(vec![1, 2, 3]));
        assert_eq!(b64url_decode("AQID=="), None);
    }
}

/// What paired devices call this computer when the person has not named it. Never the OS
/// computer name or hostname: those often carry the person's own name (#294).
pub const DEFAULT_HOST_LABEL: &str = "This computer";

/// A person's label for this computer as it is stored and shown: control characters dropped,
/// surrounding whitespace trimmed, at most 64 characters. `None` when nothing is left.
pub fn clean_host_label(raw: &str) -> Option<String> {
    let label: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .skip_while(|c| c.is_whitespace())
        .take(64)
        .collect();
    let label = label.trim_end();
    (!label.is_empty()).then(|| label.to_owned())
}

/// The name paired devices see for this computer: the person's own `configured` label, cleaned
/// by [`clean_host_label`], or [`DEFAULT_HOST_LABEL`]. The OS computer name is never read.
pub fn host_label(configured: Option<&str>) -> String {
    configured
        .and_then(clean_host_label)
        .unwrap_or_else(|| DEFAULT_HOST_LABEL.to_owned())
}

#[cfg(test)]
mod host_label_tests {
    use super::{host_label, DEFAULT_HOST_LABEL};

    #[test]
    fn the_label_is_the_configured_one_or_the_generic_default() {
        assert_eq!(host_label(None), DEFAULT_HOST_LABEL);
        assert_eq!(host_label(Some("  \n ")), DEFAULT_HOST_LABEL);
        assert_eq!(host_label(Some(" Studio\u{7} ")), "Studio");
        assert_eq!(host_label(Some(&"x".repeat(200))).chars().count(), 64);
        // Leading spaces don't count toward the 64 characters.
        let padded = format!("{}{}", " ".repeat(10), "y".repeat(64));
        assert_eq!(host_label(Some(&padded)), "y".repeat(64));
    }
}
