//! Store errors and their protocol mapping.

use tamma_core::{CoreError, ErrorCode, Seq};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("writer queue is full; retry later")]
    Overloaded,
    #[error("store is shut down")]
    Closed,
    #[error("command id {command_id} was already used with a different request")]
    CommandIdReuse { command_id: String },
    #[error("reducer for {event_type} does not support schema version {version}")]
    UnsupportedSchema { event_type: String, version: u32 },
    #[error("projection reducer rejected {event_type} at seq {seq}: {reason}")]
    Reducer {
        event_type: String,
        seq: Seq,
        reason: String,
    },
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("blob is {size} bytes; the cap is {limit} bytes")]
    BlobTooLarge { size: u64, limit: u64 },
    #[error("blob {digest} is not available ({state})")]
    BlobUnavailable { digest: String, state: &'static str },
    #[error("blob {digest} failed checksum verification")]
    BlobCorrupt { digest: String },
    #[error("store corruption: {0}")]
    Corrupt(String),
}

impl StoreError {
    pub fn code(&self) -> ErrorCode {
        match self {
            StoreError::Overloaded => ErrorCode::Overloaded,
            StoreError::Closed => ErrorCode::ShuttingDown,
            StoreError::CommandIdReuse { .. } => ErrorCode::CommandIdReuse,
            StoreError::UnsupportedSchema { .. } => ErrorCode::UnsupportedSchema,
            StoreError::Core(e) => e.code(),
            StoreError::Reducer { .. }
            | StoreError::Invalid(_)
            | StoreError::BlobTooLarge { .. }
            | StoreError::BlobUnavailable { .. } => ErrorCode::InvalidParams,
            _ => ErrorCode::Internal,
        }
    }

    /// Whether the message is safe to show a client verbatim (no internal SQL/IO details).
    pub fn is_client_facing(&self) -> bool {
        !matches!(
            self,
            StoreError::Sqlite(_) | StoreError::Io(_) | StoreError::Corrupt(_)
        )
    }
}

pub type Result<T, E = StoreError> = std::result::Result<T, E>;
