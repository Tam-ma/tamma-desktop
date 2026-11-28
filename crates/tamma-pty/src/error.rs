//! Terminal supervisor errors and their protocol mapping.

use tamma_core::ErrorCode;

use crate::lease::LeaseError;

#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("terminal {0} not found")]
    NotFound(String),
    #[error("invalid working directory: {0}")]
    InvalidCwd(String),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("failed to start the terminal: {0}")]
    Spawn(String),
    #[error("terminal {0} has exited")]
    Exited(String),
    #[error("too many live terminals (limit {0})")]
    TooMany(usize),
    #[error(transparent)]
    Lease(#[from] LeaseError),
    #[error("terminal I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

impl PtyError {
    pub fn code(&self) -> ErrorCode {
        match self {
            PtyError::NotFound(_) => ErrorCode::NotFound,
            PtyError::InvalidCwd(_) | PtyError::Invalid(_) => ErrorCode::InvalidParams,
            PtyError::Exited(_) | PtyError::Lease(_) => ErrorCode::Conflict,
            PtyError::TooMany(_) => ErrorCode::Overloaded,
            PtyError::Spawn(_) | PtyError::Io(_) => ErrorCode::Internal,
        }
    }

    /// Structured detail for clients (lease rejections).
    pub fn data(&self) -> Option<serde_json::Value> {
        match self {
            PtyError::Lease(e) => serde_json::to_value(e).ok(),
            _ => None,
        }
    }
}

pub type Result<T, E = PtyError> = std::result::Result<T, E>;
