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

/// The computer's human-readable name, shown to paired phones (e.g. "Mahmoud's MacBook Pro").
///
/// Windows: `COMPUTERNAME`. macOS: `scutil --get ComputerName` (the name from Sharing settings).
/// Linux/other: `/etc/hostname`, then `HOSTNAME`. Cached for the life of the process; `None` when
/// nothing usable is found, so callers can fall back to a localized "Your computer".
pub fn computer_name() -> Option<String> {
    static NAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    NAME.get_or_init(read_computer_name).clone()
}

fn clean_computer_name(s: String) -> Option<String> {
    let t = s.trim().trim_end_matches(".local").trim().to_owned();
    (!t.is_empty() && t.len() <= 255 && !t.contains('\0')).then_some(t)
}

fn read_computer_name() -> Option<String> {
    if cfg!(windows) {
        if let Some(n) = std::env::var("COMPUTERNAME")
            .ok()
            .and_then(clean_computer_name)
        {
            return Some(n);
        }
    }
    if cfg!(target_os = "macos") {
        if let Some(n) = tamma_core::process::Cmd::new("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(clean_computer_name)
        {
            return Some(n);
        }
    }
    fallback_computer_name(std::fs::read_to_string("/etc/hostname").ok(), "HOSTNAME")
}

fn fallback_computer_name(file: Option<String>, env_name: &str) -> Option<String> {
    file.and_then(clean_computer_name)
        .or_else(|| std::env::var(env_name).ok().and_then(clean_computer_name))
}

#[cfg(test)]
mod computer_name_tests {
    #[test]
    fn computer_name_is_trimmed_and_cached() {
        let name = super::fallback_computer_name(Some("fixture.local".into()), "");
        assert_eq!(name.as_deref(), Some("fixture"));
        assert_eq!(super::fallback_computer_name(None, ""), None);
        let a = super::computer_name();
        assert_eq!(a, super::computer_name());
        if let Some(n) = a {
            assert!(!n.is_empty() && !n.ends_with(".local") && n == n.trim());
        }
    }
}
