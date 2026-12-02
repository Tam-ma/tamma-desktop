//! Generic domain-separated Ed25519 signed envelope verification.
//!
//! Designed to be shared across server-signed governance artifacts:
//! - Command map: `kind = "command-map"`, `domain = "tamma.command-map.v1"`
//! - Access rules (5i part B): `kind = "access-rules"`, with its own domain string and keys.
//!
//! Verification uses [`ed25519_dalek::VerifyingKey::verify_strict`] so malleable or small-order
//! signatures are rejected. Every header field (`domain`, `kind`, `key_id`, `version`,
//! `schema_version`, `issued_at`) plus `SHA-256(payload_bytes)` is bound under unambiguous framing.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

/// Current supported envelope format version.
pub const ENVELOPE_VERSION: u32 = 1;

/// Default hard cap on signed envelope and decoded payload size (512 KiB).
pub const DEFAULT_MAX_ENVELOPE_BYTES: usize = 512 * 1024;

/// A pinned Ed25519 verifying key tagged with its rotation key ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedKey {
    pub key_id: &'static str,
    pub public_key: [u8; 32],
}

/// Wire JSON representation of a signed governance artifact envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedEnvelope {
    pub envelope_version: u32,
    pub kind: String,
    pub key_id: String,
    pub version: u64,
    pub schema_version: u32,
    pub issued_at: String,
    pub payload_b64: String,
    pub signature_b64: String,
}

/// Policy parameters controlling envelope verification for a specific artifact kind.
#[derive(Debug, Clone, Copy)]
pub struct EnvelopePolicy<'a> {
    /// Domain separation string bound into the signed bytes (e.g. `"tamma.command-map.v1"`).
    pub domain: &'a str,
    /// Expected `kind` field inside the envelope (e.g. `"command-map"` or `"access-rules"`).
    pub expected_kind: &'a str,
    /// Expected payload schema major version (e.g. `1`).
    pub expected_schema_version: u32,
    /// Maximum accepted size of the raw JSON envelope bytes.
    pub max_envelope_bytes: usize,
    /// Maximum accepted size of the decoded payload bytes.
    pub max_payload_bytes: usize,
    /// Pinned Ed25519 verifying keys (`CURRENT` + optional `NEXT` during rotation).
    pub trusted_keys: &'a [TrustedKey],
    /// Monotonic rollback high-water mark; any `version < min_accepted_version` is rejected.
    pub min_accepted_version: u64,
}

/// Verified envelope metadata and raw payload bytes returned by [`verify_signed_envelope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedEnvelope {
    pub kind: String,
    pub key_id: String,
    pub version: u64,
    pub schema_version: u32,
    pub issued_at: String,
    pub payload_bytes: Vec<u8>,
    pub payload_sha256: [u8; 32],
}

/// Errors returned when parsing or verifying a [`SignedEnvelope`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EnvelopeError {
    #[error("signed envelope exceeds maximum size ({actual} > {max} bytes)")]
    EnvelopeTooLarge { actual: usize, max: usize },
    #[error("invalid envelope policy domain `{domain}`")]
    InvalidDomain { domain: String },
    #[error("malformed signed envelope JSON: {0}")]
    MalformedJson(String),
    #[error("unsupported envelope version {got} (expected {ENVELOPE_VERSION})")]
    UnsupportedEnvelopeVersion { got: u32 },
    #[error("envelope kind `{got}` does not match expected `{expected}`")]
    KindMismatch { expected: String, got: String },
    #[error("invalid key_id `{key_id}` (must match ^[a-z0-9-]{{1,40}}$)")]
    InvalidKeyId { key_id: String },
    #[error("unknown signing key_id `{key_id}`")]
    UnknownKeyId { key_id: String },
    #[error("invalid issued_at timestamp `{issued_at}` (must be strict RFC 3339 UTC ending in Z)")]
    InvalidIssuedAt { issued_at: String },
    #[error("unsupported schema_version {got} (expected {expected})")]
    UnsupportedSchemaVersion { expected: u32, got: u32 },
    #[error("invalid artifact version {version} (must be >= 1)")]
    InvalidVersion { version: u64 },
    #[error("artifact version {version} is older than high-water mark {min_accepted_version}")]
    RollbackRejected {
        version: u64,
        min_accepted_version: u64,
    },
    #[error("invalid base64url (no-pad) encoding in `{field}`")]
    InvalidBase64 { field: &'static str },
    #[error("decoded payload exceeds maximum size ({actual} > {max} bytes)")]
    PayloadTooLarge { actual: usize, max: usize },
    #[error("Ed25519 signature must be 64 bytes (got {actual})")]
    InvalidSignatureLength { actual: usize },
    #[error("invalid Ed25519 public key configured for `{key_id}`")]
    InvalidPublicKey { key_id: String },
    #[error("Ed25519 strict signature verification failed")]
    SignatureVerificationFailed,
}

/// Validates a `key_id` or `kind` token against `^[a-z0-9-]{1,40}$`.
pub fn is_valid_token_id(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validates a domain separation string (non-empty printable ASCII without whitespace or newlines).
pub fn is_valid_domain(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !b.is_ascii_whitespace())
}

/// Validates a strict RFC 3339 UTC timestamp ending with `'Z'` and using `'T'` separator.
/// Rejects offsets like `+00:00`, lowercase `t`/`z`, whitespace, or newlines so newline-framed
/// signing bytes cannot be ambiguous.
pub fn is_valid_rfc3339_utc(s: &str) -> bool {
    if !(20..=32).contains(&s.len()) || !s.ends_with('Z') || !s.contains('T') {
        return false;
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b':' | b'T' | b'Z' | b'.'))
    {
        return false;
    }
    OffsetDateTime::parse(s, &Rfc3339).is_ok_and(|dt| dt.offset() == UtcOffset::UTC)
}

/// Constructs the canonical, unambiguously framed byte sequence signed by Ed25519:
///
/// `domain || "\n" || kind || "\n" || key_id || "\n" || version (u64 BE) || schema_version (u32 BE) || issued_at || "\n" || SHA-256(payload_bytes)`
pub fn build_signing_input(
    domain: &str,
    kind: &str,
    key_id: &str,
    version: u64,
    schema_version: u32,
    issued_at: &str,
    payload_sha256: &[u8; 32],
) -> Vec<u8> {
    let cap = domain.len() + kind.len() + key_id.len() + issued_at.len() + 4 + 8 + 4 + 32;
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(domain.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(kind.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(key_id.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(&schema_version.to_be_bytes());
    out.extend_from_slice(issued_at.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(payload_sha256);
    out
}

/// Parses and strictly verifies a JSON-encoded [`SignedEnvelope`] under `policy`.
///
/// Enforces:
/// 1. Raw envelope and decoded payload size bounds.
/// 2. Strict envelope version, `kind`, `schema_version`, `key_id`, and RFC 3339 UTC `issued_at`.
/// 3. Monotonic rollback protection (`version >= min_accepted_version`, `version >= 1`).
/// 4. Strict Ed25519 verification (`verify_strict`) against `policy.trusted_keys`.
pub fn verify_signed_envelope(
    bytes: &[u8],
    policy: &EnvelopePolicy<'_>,
) -> Result<VerifiedEnvelope, EnvelopeError> {
    if !is_valid_domain(policy.domain) {
        return Err(EnvelopeError::InvalidDomain {
            domain: policy.domain.to_owned(),
        });
    }
    if bytes.len() > policy.max_envelope_bytes {
        return Err(EnvelopeError::EnvelopeTooLarge {
            actual: bytes.len(),
            max: policy.max_envelope_bytes,
        });
    }

    let env: SignedEnvelope =
        serde_json::from_slice(bytes).map_err(|e| EnvelopeError::MalformedJson(e.to_string()))?;

    if env.envelope_version != ENVELOPE_VERSION {
        return Err(EnvelopeError::UnsupportedEnvelopeVersion {
            got: env.envelope_version,
        });
    }
    if !is_valid_token_id(&env.kind) || env.kind != policy.expected_kind {
        return Err(EnvelopeError::KindMismatch {
            expected: policy.expected_kind.to_owned(),
            got: env.kind,
        });
    }
    if !is_valid_token_id(&env.key_id) {
        return Err(EnvelopeError::InvalidKeyId { key_id: env.key_id });
    }
    if !is_valid_rfc3339_utc(&env.issued_at) {
        return Err(EnvelopeError::InvalidIssuedAt {
            issued_at: env.issued_at,
        });
    }
    if env.schema_version != policy.expected_schema_version {
        return Err(EnvelopeError::UnsupportedSchemaVersion {
            expected: policy.expected_schema_version,
            got: env.schema_version,
        });
    }
    if env.version == 0 {
        return Err(EnvelopeError::InvalidVersion {
            version: env.version,
        });
    }
    if env.version < policy.min_accepted_version {
        return Err(EnvelopeError::RollbackRejected {
            version: env.version,
            min_accepted_version: policy.min_accepted_version,
        });
    }

    let trusted = policy
        .trusted_keys
        .iter()
        .find(|k| k.key_id == env.key_id)
        .ok_or_else(|| EnvelopeError::UnknownKeyId {
            key_id: env.key_id.clone(),
        })?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(env.payload_b64.as_bytes())
        .map_err(|_| EnvelopeError::InvalidBase64 {
            field: "payload_b64",
        })?;
    if payload_bytes.len() > policy.max_payload_bytes {
        return Err(EnvelopeError::PayloadTooLarge {
            actual: payload_bytes.len(),
            max: policy.max_payload_bytes,
        });
    }

    let sig_vec = URL_SAFE_NO_PAD
        .decode(env.signature_b64.as_bytes())
        .map_err(|_| EnvelopeError::InvalidBase64 {
            field: "signature_b64",
        })?;
    let sig_bytes: [u8; 64] = sig_vec
        .try_into()
        .map_err(|v: Vec<u8>| EnvelopeError::InvalidSignatureLength { actual: v.len() })?;
    let signature = Signature::from_bytes(&sig_bytes);

    let vk = VerifyingKey::from_bytes(&trusted.public_key).map_err(|_| {
        EnvelopeError::InvalidPublicKey {
            key_id: env.key_id.clone(),
        }
    })?;

    let payload_sha256: [u8; 32] = Sha256::digest(&payload_bytes).into();
    let signing_input = build_signing_input(
        policy.domain,
        &env.kind,
        &env.key_id,
        env.version,
        env.schema_version,
        &env.issued_at,
        &payload_sha256,
    );

    vk.verify_strict(&signing_input, &signature)
        .map_err(|_| EnvelopeError::SignatureVerificationFailed)?;

    Ok(VerifiedEnvelope {
        kind: env.kind,
        key_id: env.key_id,
        version: env.version,
        schema_version: env.schema_version,
        issued_at: env.issued_at,
        payload_bytes,
        payload_sha256,
    })
}

/// Test-only helper to produce a valid JSON-encoded [`SignedEnvelope`].
/// Gated to tests and the `test-fixtures` feature; never compiled into release binaries.
#[cfg(any(test, feature = "test-fixtures"))]
#[allow(clippy::too_many_arguments)]
pub fn sign_envelope_for_tests(
    signing_key: &ed25519_dalek::SigningKey,
    domain: &str,
    kind: &str,
    key_id: &str,
    version: u64,
    schema_version: u32,
    issued_at: &str,
    payload_bytes: &[u8],
) -> Result<Vec<u8>, EnvelopeError> {
    use ed25519_dalek::Signer as _;

    if !is_valid_domain(domain) {
        return Err(EnvelopeError::InvalidDomain {
            domain: domain.to_owned(),
        });
    }
    if !is_valid_token_id(kind) {
        return Err(EnvelopeError::KindMismatch {
            expected: "valid-token".to_owned(),
            got: kind.to_owned(),
        });
    }
    if !is_valid_token_id(key_id) {
        return Err(EnvelopeError::InvalidKeyId {
            key_id: key_id.to_owned(),
        });
    }
    if !is_valid_rfc3339_utc(issued_at) {
        return Err(EnvelopeError::InvalidIssuedAt {
            issued_at: issued_at.to_owned(),
        });
    }
    let payload_sha256: [u8; 32] = Sha256::digest(payload_bytes).into();
    let signing_input = build_signing_input(
        domain,
        kind,
        key_id,
        version,
        schema_version,
        issued_at,
        &payload_sha256,
    );
    let sig = signing_key.sign(&signing_input);
    let env = SignedEnvelope {
        envelope_version: ENVELOPE_VERSION,
        kind: kind.to_owned(),
        key_id: key_id.to_owned(),
        version,
        schema_version,
        issued_at: issued_at.to_owned(),
        payload_b64: URL_SAFE_NO_PAD.encode(payload_bytes),
        signature_b64: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
    };
    serde_json::to_vec(&env).map_err(|e| EnvelopeError::MalformedJson(e.to_string()))
}
