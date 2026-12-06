//! Errors of store B.

use std::path::PathBuf;
use std::sync::Arc;

/// Every failure store B reports. Clone, so one batch failure can answer every draft in it.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ContextError {
    /// B did not open, or its writer has stopped. A producer records `contextError: "unavailable"`.
    #[error("context store unavailable: {0}")]
    Unavailable(String),
    /// The writer's queue is full. A producer records `contextError: "busy"`; nothing waits on B.
    #[error("context store busy")]
    Busy,
    /// Another process holds `context/.lock`.
    #[error("another process holds the context store lock")]
    Locked,
    /// A folder or file under `context/` belongs to another user.
    #[error("`{0}` is owned by another user")]
    UnsafeOwner(PathBuf),
    /// Something under `context/` is neither a plain folder nor a plain file (a link, a socket).
    #[error("`{0}` is not a plain file or folder")]
    Unsafe(PathBuf),
    /// Stored bytes failed their check: a bad frame, a bad zstd checksum, a blob hash mismatch.
    #[error("context data is corrupt: {0}")]
    Corrupt(String),
    /// No record or blob under that reference.
    #[error("no such context record or blob")]
    NotFound,
    /// The request itself is malformed (a bad `contextRef`, a project id with `:`).
    #[error("invalid context request: {0}")]
    Invalid(String),
    /// A record is over the 1 MiB frame limit even after its large values moved to blobs.
    #[error("context record is {0} bytes; a frame holds at most 1 MiB")]
    TooLarge(usize),
    #[error("context store io: {0}")]
    Io(Arc<std::io::Error>),
    #[error("context index: {0}")]
    Sql(Arc<rusqlite::Error>),
}

impl ContextError {
    /// The short code a producer writes as `contextError` on its store A event.
    pub fn code(&self) -> &'static str {
        match self {
            ContextError::Unavailable(_) => "unavailable",
            ContextError::Busy => "busy",
            _ => "failed",
        }
    }
}

impl From<std::io::Error> for ContextError {
    fn from(e: std::io::Error) -> Self {
        ContextError::Io(Arc::new(e))
    }
}

impl From<rusqlite::Error> for ContextError {
    fn from(e: rusqlite::Error) -> Self {
        ContextError::Sql(Arc::new(e))
    }
}

impl From<serde_json::Error> for ContextError {
    fn from(e: serde_json::Error) -> Self {
        ContextError::Corrupt(e.to_string())
    }
}

pub type Result<T, E = ContextError> = std::result::Result<T, E>;
