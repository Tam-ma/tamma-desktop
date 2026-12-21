//! Shared error type and stable JSON-RPC error codes.

use serde::{Deserialize, Serialize};

/// The halt code a Tamma AI run records when it stops on a step this computer cannot run as
/// asked (protocol v3 fields or call kinds its runtime would drop). Desktop's Brain backends
/// write it; the devruns runtime reads it.
pub const UNSUPPORTED_STEP_HALT: &str = "unsupported_step";

/// The error an issue cycle's coding child returns when it halted with
/// [`UNSUPPORTED_STEP_HALT`], so its parent fails instead of reading an ordinary halt.
pub const CHILD_UNSUPPORTED_STEP: &str = "DEVRUN.CHILD.UNSUPPORTED_STEP";

/// Stable JSON-RPC 2.0 error codes used across the daemon protocol.
///
/// The `-32700..=-32600` range is reserved by JSON-RPC itself; Tamma application errors live in
/// the implementation-defined `-32099..=-32000` server range so they never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ParseError,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    Internal,
    /// Client and daemon disagree on the protocol major version.
    ProtocolMismatch,
    /// A method other than `daemon.hello` was called before negotiation.
    HelloRequired,
    /// A frame exceeded the 1 MiB ceiling.
    FrameTooLarge,
    /// A frame had a malformed length or unknown/unnegotiated kind.
    MalformedFrame,
    /// The writer mailbox or connection budget is full; retry later.
    Overloaded,
    /// A `command_id` was reused with a different request payload.
    CommandIdReuse,
    /// A Dynamic Consistency Boundary precondition failed (409-style domain conflict).
    Conflict,
    /// The daemon is draining and no longer admits work.
    ShuttingDown,
    /// The event schema version is not supported by the affected reducer.
    UnsupportedSchema,
    /// The requested resource does not exist.
    NotFound,
}

impl ErrorCode {
    /// Numeric JSON-RPC code.
    pub fn code(self) -> i64 {
        match self {
            ErrorCode::ParseError => -32700,
            ErrorCode::InvalidRequest => -32600,
            ErrorCode::MethodNotFound => -32601,
            ErrorCode::InvalidParams => -32602,
            ErrorCode::Internal => -32603,
            ErrorCode::ProtocolMismatch => -32001,
            ErrorCode::HelloRequired => -32002,
            ErrorCode::FrameTooLarge => -32003,
            ErrorCode::MalformedFrame => -32004,
            ErrorCode::Overloaded => -32005,
            ErrorCode::CommandIdReuse => -32009,
            ErrorCode::Conflict => -32010,
            ErrorCode::ShuttingDown => -32011,
            ErrorCode::UnsupportedSchema => -32012,
            ErrorCode::NotFound => -32013,
        }
    }

    /// Reverse lookup used by clients.
    pub fn from_code(code: i64) -> Option<Self> {
        const ALL: [ErrorCode; 15] = [
            ErrorCode::ParseError,
            ErrorCode::InvalidRequest,
            ErrorCode::MethodNotFound,
            ErrorCode::InvalidParams,
            ErrorCode::Internal,
            ErrorCode::ProtocolMismatch,
            ErrorCode::HelloRequired,
            ErrorCode::FrameTooLarge,
            ErrorCode::MalformedFrame,
            ErrorCode::Overloaded,
            ErrorCode::CommandIdReuse,
            ErrorCode::Conflict,
            ErrorCode::ShuttingDown,
            ErrorCode::UnsupportedSchema,
            ErrorCode::NotFound,
        ];
        ALL.into_iter().find(|c| c.code() == code)
    }
}

/// Validation and domain errors raised by `tamma-core` types.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid event type `{0}`: expected AGGREGATE.ACTION.STATUS (A-Z, 0-9, _)")]
    InvalidEventType(String),
    #[error("invalid tag: {0}")]
    InvalidTag(String),
    #[error("invalid sequence number `{0}`")]
    InvalidSeq(String),
    #[error("invalid command id `{0}`: expected a UUIDv7")]
    InvalidCommandId(String),
    #[error("invalid principal id: {0}")]
    InvalidPrincipal(String),
    #[error("event payload is {size} bytes; inline limit is {limit} bytes")]
    PayloadTooLarge { size: usize, limit: usize },
    #[error("invalid event: {0}")]
    InvalidEvent(String),
    #[error("protocol major version {client} is not supported (daemon speaks {server})")]
    ProtocolMismatch { client: u16, server: u16 },
    #[error("state root error: {0}")]
    StateRoot(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl CoreError {
    /// Maps the error onto the closest stable protocol code.
    pub fn code(&self) -> ErrorCode {
        match self {
            CoreError::ProtocolMismatch { .. } => ErrorCode::ProtocolMismatch,
            CoreError::Io(_) | CoreError::StateRoot(_) => ErrorCode::Internal,
            _ => ErrorCode::InvalidParams,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for code in -32800..-31900 {
            if let Some(c) = ErrorCode::from_code(code) {
                assert_eq!(c.code(), code);
                assert!(seen.insert(code));
            }
        }
        assert_eq!(seen.len(), 15);
    }
}
