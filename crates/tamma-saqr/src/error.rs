//! Typed errors. Every refusal carries a stable dotted `code` (wire contract) and a static,
//! content-free message — never key material, tokens or payload bytes.

use std::fmt;

/// Coarse classification used by hosts to map errors onto their own status codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Invalid,
    Unauthenticated,
    Forbidden,
    NotFound,
    Conflict,
    Expired,
    RateLimited,
    Internal,
}

/// A typed Saqr error.
#[derive(Debug, Clone, PartialEq)]
pub struct SaqrError {
    pub kind: ErrorKind,
    pub code: &'static str,
    pub message: String,
    /// Optional structured, content-free details (e.g. a restore preview).
    pub data: Option<serde_json::Value>,
}

pub type Result<T> = std::result::Result<T, SaqrError>;

impl SaqrError {
    pub fn new(kind: ErrorKind, code: &'static str, message: impl Into<String>) -> Self {
        SaqrError {
            kind,
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: serde_json::Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, code, message)
    }

    pub fn unauthenticated(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unauthenticated, code, message)
    }

    pub fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Forbidden, code, message)
    }

    pub fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, code, message)
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Conflict, code, message)
    }

    pub fn expired(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Expired, code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, codes::INTERNAL, message)
    }

    /// The keychain has no Saqr root key, yet `saqr.sqlite` holds secrets wrapped under one.
    /// A new key could never unwrap them, so none is made.
    pub fn root_key_missing() -> Self {
        Self::new(
            ErrorKind::Internal,
            codes::ROOT_KEY_MISSING,
            "the keychain item that unlocks remote access is missing; restore it from a \
             keychain backup, or pair your devices again on purpose to start over",
        )
    }
}

impl fmt::Display for SaqrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SaqrError {}

impl From<rusqlite::Error> for SaqrError {
    fn from(e: rusqlite::Error) -> Self {
        // SQLite errors can quote statement text but never bound values.
        SaqrError::new(ErrorKind::Internal, codes::STORE, e.to_string())
    }
}

impl From<std::io::Error> for SaqrError {
    fn from(e: std::io::Error) -> Self {
        SaqrError::new(ErrorKind::Internal, codes::STORE, e.to_string())
    }
}

/// Stable error codes (wire contract shared with `@tamma/saqr-protocol`).
pub mod codes {
    pub const INVALID_PARAMS: &str = "SAQR.INVALID_PARAMS";
    pub const UNKNOWN_METHOD: &str = "SAQR.UNKNOWN_METHOD";
    pub const INTERNAL: &str = "SAQR.INTERNAL";
    pub const STORE: &str = "SAQR.STORE";
    pub const ROOT_KEY_MISSING: &str = "SAQR.ROOT_KEY_MISSING";

    pub const QR_MALFORMED: &str = "PAIRING.QR_MALFORMED";
    pub const QR_UNSUPPORTED_VERSION: &str = "PAIRING.QR_UNSUPPORTED_VERSION";
    pub const BUNDLE_INVALID: &str = "PAIRING.HOST_BUNDLE_INVALID";
    pub const INVITATION_UNKNOWN: &str = "PAIRING.INVITATION_UNKNOWN";
    pub const INVITATION_EXPIRED: &str = "PAIRING.INVITATION_EXPIRED";
    pub const INVITATION_USED: &str = "PAIRING.INVITATION_USED";
    pub const PAIRING_RATE_LIMITED: &str = "PAIRING.RATE_LIMITED";
    pub const PAIRING_KEY_MISMATCH: &str = "PAIRING.KEY_MISMATCH";
    pub const SAS_MISMATCH: &str = "PAIRING.SAS_MISMATCH";
    pub const REQUEST_UNKNOWN: &str = "PAIRING.REQUEST_UNKNOWN";
    pub const NOT_PENDING: &str = "PAIRING.NOT_PENDING";
    pub const PAIRING_PENDING: &str = "PAIRING.PENDING";
    pub const PAIRING_REJECTED: &str = "PAIRING.REJECTED";
    pub const ALREADY_PAIRED: &str = "PAIRING.DEVICE_ALREADY_PAIRED";

    pub const NOISE_HANDSHAKE: &str = "NOISE.HANDSHAKE_FAILED";
    pub const NOISE_DECRYPT: &str = "NOISE.DECRYPT_FAILED";
    pub const NOISE_NONCE_EXHAUSTED: &str = "NOISE.NONCE_EXHAUSTED";
    pub const FRAME_TOO_LARGE: &str = "FRAME.TOO_LARGE";
    pub const FRAME_MALFORMED: &str = "FRAME.MALFORMED";
    pub const FRAME_TIMEOUT: &str = "FRAME.REASSEMBLY_TIMEOUT";

    pub const DPOP_MALFORMED: &str = "DPOP.MALFORMED";
    pub const DPOP_UNSUPPORTED_ALG: &str = "DPOP.UNSUPPORTED_ALG";
    pub const DPOP_BAD_JWK: &str = "DPOP.BAD_JWK";
    pub const DPOP_BAD_SIGNATURE: &str = "DPOP.BAD_SIGNATURE";
    pub const DPOP_KEY_MISMATCH: &str = "DPOP.KEY_MISMATCH";
    pub const DPOP_HTM: &str = "DPOP.HTM_MISMATCH";
    pub const DPOP_HTU: &str = "DPOP.HTU_MISMATCH";
    pub const DPOP_STALE: &str = "DPOP.STALE";
    pub const DPOP_BAD_JTI: &str = "DPOP.BAD_JTI";
    pub const DPOP_REPLAY: &str = "DPOP.REPLAY";
    pub const DPOP_CACHE_FULL: &str = "DPOP.REPLAY_CACHE_FULL";
    pub const DPOP_NONCE: &str = "DPOP.NONCE_MISMATCH";
    pub const DPOP_ATH: &str = "DPOP.ATH_MISMATCH";

    pub const DEVICE_UNKNOWN: &str = "DEVICE.UNKNOWN";
    pub const DEVICE_REVOKED: &str = "DEVICE.REVOKED";
    pub const DEVICE_FENCED: &str = "DEVICE.GENERATION_FENCED";
    pub const DEVICE_KEY_MISMATCH: &str = "DEVICE.KEY_MISMATCH";
    pub const DEVICE_REPAIR_REQUIRED: &str = "DEVICE.REPAIR_REQUIRED";
    pub const SESSION_UNKNOWN: &str = "SESSION.UNKNOWN";

    pub const ENVELOPE_MALFORMED: &str = "ENVELOPE.MALFORMED";
    pub const ENVELOPE_EXPIRED: &str = "ENVELOPE.EXPIRED";
    pub const ENVELOPE_AUTH: &str = "ENVELOPE.AUTH_FAILED";
    pub const ENVELOPE_ROUTING: &str = "ENVELOPE.ROUTING_MISMATCH";
    pub const ENVELOPE_EPOCH: &str = "ENVELOPE.EPOCH_UNKNOWN";
    pub const ENVELOPE_PURPOSE: &str = "ENVELOPE.PURPOSE_MISMATCH";

    pub const PTY_FORBIDDEN: &str = "REMOTE.PTY_FORBIDDEN";
    pub const METHOD_FORBIDDEN: &str = "REMOTE.METHOD_FORBIDDEN";
    pub const LIVE_REQUIRED: &str = "REMOTE.LIVE_REQUIRED";
    pub const COMMAND_FAILED: &str = "REMOTE.COMMAND_FAILED";
    pub const COMMAND_ID_REUSED: &str = "COMMAND.ID_REUSED";
    pub const COMMAND_INTERRUPTED: &str = "COMMAND.INTERRUPTED";
    pub const ROUTE_UNKNOWN: &str = "REMOTE.ROUTE_UNKNOWN";
    pub const ROUTE_UNAVAILABLE: &str = "REMOTE.ROUTE_UNAVAILABLE";
    pub const PEER_OWNER_MISMATCH: &str = "REMOTE.PEER_OWNER_MISMATCH";
    pub const SIGN_IN_REQUIRED: &str = "REMOTE.SIGN_IN_REQUIRED";
    pub const RATE_LIMITED: &str = "REMOTE.RATE_LIMITED";

    pub const BACKUP_MALFORMED: &str = "BACKUP.MALFORMED";
    pub const BACKUP_PARAMS: &str = "BACKUP.PARAMS_REJECTED";
    pub const BACKUP_UNLOCK: &str = "BACKUP.UNLOCK_FAILED";
    pub const BACKUP_WEAK_PASSPHRASE: &str = "BACKUP.PASSPHRASE_TOO_SHORT";
    pub const BACKUP_CONFIRM: &str = "BACKUP.CONFIRMATION_REQUIRED";
    pub const BACKUP_REGISTRY: &str = "BACKUP.REGISTRY_UNVERIFIED";
}
