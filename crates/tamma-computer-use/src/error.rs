//! Stable, client-facing errors. Every error carries a machine-readable `code` from [`codes`]
//! so callers (and the Desktop) can render honest failure states.

use serde::Serialize;
use serde_json::Value;

/// Broad error class, mapped to JSON-RPC codes by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Invalid,
    NotFound,
    Conflict,
    /// A hard restriction (exclusion, missing grant, wrong controller).
    Forbidden,
    /// The backend cannot perform this operation at all.
    Unsupported,
    /// The platform / tool / permission is not present on this host right now.
    Unavailable,
    /// A lease, grant or ref expired or went stale.
    Expired,
    /// Control is paused for the human.
    Paused,
    /// The request must be decided by a human (signing, credentials).
    Escalated,
    Internal,
}

/// Stable error codes.
pub mod codes {
    pub const INVALID: &str = "INVALID";
    pub const NOT_FOUND: &str = "NOT_FOUND";
    pub const PATH_ESCAPE: &str = "PATH_ESCAPE";
    pub const PROFILE_INVALID: &str = "PROFILE_INVALID";
    pub const PROFILE_IN_USE: &str = "PROFILE_IN_USE";
    pub const PROFILE_PERMISSIONS: &str = "PROFILE_PERMISSIONS";
    pub const READING_ROOM_ISOLATED: &str = "READING_ROOM_ISOLATED";
    pub const STALE_REF: &str = "STALE_REF";
    pub const UNSUPPORTED: &str = "UNSUPPORTED";
    pub const PLATFORM_UNAVAILABLE: &str = "PLATFORM_UNAVAILABLE";
    pub const GRANT_REQUIRED: &str = "GRANT_REQUIRED";
    pub const GRANT_SCOPE_CHANGED: &str = "GRANT_SCOPE_CHANGED";
    pub const DEBUG_PROFILE_REFUSED: &str = "DEBUG_PROFILE_REFUSED";
    pub const RECORDING_CONSENT: &str = "RECORDING_CONSENT";
    pub const DEVICE_NOT_PINNED: &str = "DEVICE_NOT_PINNED";
    pub const STALE_GEOMETRY: &str = "STALE_GEOMETRY";
    pub const NOT_CONTROLLER: &str = "NOT_CONTROLLER";
    pub const HOST_IDENTITY_MISMATCH: &str = "HOST_IDENTITY_MISMATCH";
    pub const LINK_LOST: &str = "LINK_LOST";
    pub const CAPTURE_DENIED: &str = "CAPTURE_DENIED";
    pub const LEASE_REQUIRED: &str = "LEASE_REQUIRED";
    pub const LEASE_EXPIRED: &str = "LEASE_EXPIRED";
    pub const LEASE_REVOKED: &str = "LEASE_REVOKED";
    pub const ACTION_NOT_ALLOWED: &str = "ACTION_NOT_ALLOWED";
    pub const PAUSED: &str = "PAUSED";
    pub const EXCLUDED_TARGET: &str = "EXCLUDED_TARGET";
    pub const SECURE_FIELD: &str = "SECURE_FIELD";
    pub const FOCUS_RACE: &str = "FOCUS_RACE";
    pub const OVERLAY: &str = "OVERLAY";
    pub const UNLISTED_WINDOW: &str = "UNLISTED_WINDOW";
    pub const TARGET_CHANGED: &str = "TARGET_CHANGED";
    pub const SAFETY_HOOKS_MISSING: &str = "SAFETY_HOOKS_MISSING";
    pub const POLICY_REFUSED: &str = "POLICY_REFUSED";
    pub const CONFIRMATION_REQUIRED: &str = "CONFIRMATION_REQUIRED";
    pub const ENTRY_POINT_FORBIDDEN: &str = "ENTRY_POINT_FORBIDDEN";
    pub const REPLAY_NEVER_INJECTS: &str = "REPLAY_NEVER_INJECTS";
    pub const UNCERTAIN_EFFECT: &str = "UNCERTAIN_EFFECT";
    pub const HUMAN_ESCALATION: &str = "HUMAN_ESCALATION";
    pub const CONSENT_REQUIRED: &str = "CONSENT_REQUIRED";
    pub const AUDIT_FAILED: &str = "AUDIT_FAILED";
    pub const COMMAND_FAILED: &str = "COMMAND_FAILED";
    pub const INTERNAL: &str = "INTERNAL";
}

/// A broker error.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CuError {
    pub kind: ErrorKind,
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl CuError {
    pub fn new(kind: ErrorKind, code: &'static str, message: impl Into<String>) -> Self {
        CuError {
            kind,
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, codes::INVALID, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, codes::NOT_FOUND, message)
    }

    pub fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Forbidden, code, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported, codes::UNSUPPORTED, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unavailable, codes::PLATFORM_UNAVAILABLE, message)
    }

    pub fn expired(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Expired, code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, codes::INTERNAL, message)
    }
}

impl std::fmt::Display for CuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CuError {}

impl From<std::io::Error> for CuError {
    fn from(e: std::io::Error) -> Self {
        CuError::internal(format!("i/o failure: {}", e.kind()))
    }
}

pub type Result<T, E = CuError> = std::result::Result<T, E>;
