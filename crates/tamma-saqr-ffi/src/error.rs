#![deny(unsafe_code)]
//! The single error type crossing the FFI boundary: a stable dotted `code` (the same wire
//! contract as [`tamma_saqr::codes`]) and a static, content-free message.

use tamma_saqr::SaqrError;

/// Bridge-local codes (everything else is forwarded verbatim from `tamma-saqr`).
pub(crate) mod codes {
    pub const KEY_LENGTH: &str = "FFI.KEY_LENGTH";
    pub const INVALID_JSON: &str = "FFI.INVALID_JSON";
    pub const SESSION_STATE: &str = "SESSION.STATE";
    pub const PUSH_MALFORMED: &str = "PUSH.MALFORMED";
    pub const PUSH_NOT_CONTENT_FREE: &str = "PUSH.NOT_CONTENT_FREE";
    pub const QUEUE_UNKNOWN: &str = "QUEUE.UNKNOWN_COMMAND";
    pub const QUEUE_TRANSITION: &str = "QUEUE.ILLEGAL_TRANSITION";
    pub const QUEUE_NOT_EDITABLE: &str = "QUEUE.NOT_EDITABLE";
    pub const QUEUE_ID_REUSED: &str = "QUEUE.COMMAND_ID_REUSED";
    pub const QUEUE_NOT_RETRYABLE: &str = "QUEUE.NOT_RETRYABLE";
    pub const QUEUE_MALFORMED: &str = "QUEUE.MALFORMED";
}

/// A typed refusal from the Saqr bridge.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum SaqrFfiError {
    /// A protocol, crypto, policy or state refusal with its stable wire `code`.
    #[error("{code}: {message}")]
    Refused { code: String, message: String },
}

impl SaqrFfiError {
    pub(crate) fn new(code: &str, message: &str) -> Self {
        SaqrFfiError::Refused {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }

    /// The stable dotted code (e.g. `REMOTE.PTY_FORBIDDEN`).
    pub fn code(&self) -> &str {
        match self {
            SaqrFfiError::Refused { code, .. } => code,
        }
    }
}

impl From<SaqrError> for SaqrFfiError {
    fn from(e: SaqrError) -> Self {
        SaqrFfiError::Refused {
            code: e.code.to_owned(),
            message: e.message,
        }
    }
}

pub(crate) type FfiResult<T> = std::result::Result<T, SaqrFfiError>;
