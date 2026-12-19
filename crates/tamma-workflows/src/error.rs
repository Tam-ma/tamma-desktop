//! The crate's single error type: a JSON-RPC error code, a client-facing message and optional
//! structured data (violations, the current revision on a conflict, ...).

use serde_json::Value;
use tamma_core::ErrorCode;

/// A typed, client-facing failure.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct WorkflowError {
    pub code: ErrorCode,
    pub message: String,
    pub data: Option<Value>,
}

pub type Result<T> = std::result::Result<T, WorkflowError>;

impl WorkflowError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        WorkflowError {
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
        Self::new(ErrorCode::InvalidParams, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    /// A stable machine code (`DOCUMENT.TYPE.UNKNOWN`, `GOVERNANCE.DENIED`, ...) in `data.code`.
    pub fn coded(code: ErrorCode, stable: &str, message: impl Into<String>) -> Self {
        Self::new(code, message).with_data(serde_json::json!({ "code": stable }))
    }

    /// A Git failure at a step that commits, merges or pushes: a blocked secret keeps its code
    /// (`REPO.BLOCKED_SECRET`) and its step and counts (never a name); anything else is a
    /// conflict with Git's message.
    pub fn from_git(e: tamma_git::GitError) -> Self {
        match &e {
            tamma_git::GitError::SecretBlocked(b) => {
                Self::new(ErrorCode::Conflict, e.to_string()).with_data(b.data())
            }
            _ => Self::conflict(e.to_string()),
        }
    }

    /// Whether the staged-secret guard stopped this step.
    pub fn is_blocked_secret(&self) -> bool {
        self.stable_code() == Some(tamma_git::hygiene::BLOCKED_SECRET_CODE)
    }

    /// The stable machine code carried in `data.code`, if any.
    pub fn stable_code(&self) -> Option<&str> {
        self.data.as_ref()?.get("code")?.as_str()
    }
}

/// `data.code` of a store failure that is the storage's own (I/O, a full or read-only disk, a
/// corrupt file, a lock that never cleared), as opposed to a query or a constraint.
pub const STORAGE_FAILURE_CODE: &str = "STORE.STORAGE_FAILED";

impl WorkflowError {
    /// Whether this is a storage failure ([`STORAGE_FAILURE_CODE`]): only these put held-call
    /// approvals in trouble.
    pub fn is_storage_failure(&self) -> bool {
        self.stable_code() == Some(STORAGE_FAILURE_CODE)
    }

    /// A storage failure ([`STORAGE_FAILURE_CODE`]).
    pub fn storage(message: impl Into<String>) -> Self {
        Self::coded(ErrorCode::Internal, STORAGE_FAILURE_CODE, message)
    }
}

/// Whether SQLite failed because of the storage under it, not the statement.
fn is_storage_error(e: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode as C;
    matches!(
        e.sqlite_error_code(),
        Some(
            C::SystemIoFailure
                | C::DiskFull
                | C::ReadOnly
                | C::DatabaseCorrupt
                | C::NotADatabase
                | C::DatabaseBusy
                | C::DatabaseLocked
                | C::CannotOpen
                | C::FileLockingProtocolFailed
                | C::NoLargeFileSupport
        )
    )
}

impl From<rusqlite::Error> for WorkflowError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!(error = %e, "workflow store failure");
        if is_storage_error(&e) {
            return WorkflowError::storage("internal workflow store error");
        }
        WorkflowError::internal("internal workflow store error")
    }
}

impl From<serde_json::Error> for WorkflowError {
    fn from(e: serde_json::Error) -> Self {
        WorkflowError::internal(format!("encoding failure: {e}"))
    }
}
