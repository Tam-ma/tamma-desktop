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
    /// (`REPO.BLOCKED_SECRET`) and its step and counts (never a name), a program only the person
    /// can allow keeps its code; anything else is a conflict with Git's message.
    pub fn from_git(e: tamma_git::GitError) -> Self {
        match &e {
            tamma_git::GitError::SecretBlocked(b) => {
                Self::new(ErrorCode::Conflict, e.to_string()).with_data(b.data())
            }
            tamma_git::GitError::RepositoryPrograms(_) => Self::coded(
                ErrorCode::Conflict,
                tamma_git::error::REPOSITORY_PROGRAMS_CODE,
                e.to_string(),
            ),
            _ => Self::conflict(e.to_string()),
        }
    }

    /// [`Self::from_git`] for a step whose other Git failures carry `code`.
    pub fn from_git_step(code: &str, e: tamma_git::GitError) -> Self {
        match e {
            tamma_git::GitError::RepositoryPrograms(_) => Self::from_git(e),
            e => Self::coded(ErrorCode::Conflict, code, e.to_string()),
        }
    }

    /// Whether the staged-secret guard stopped this step.
    pub fn is_blocked_secret(&self) -> bool {
        self.stable_code() == Some(tamma_git::hygiene::BLOCKED_SECRET_CODE)
    }

    /// Whether the connector repository guard refused this step before any network call.
    pub fn is_repo_guard_refusal(&self) -> bool {
        matches!(
            self.stable_code(),
            Some(
                "CONNECTOR.REPO.CONSENT_REQUIRED"
                    | "CONNECTOR.REPO.DENIED"
                    | "CONNECTOR.REPO.REDIRECT"
                    | "CONNECTOR.REPO.ID_MISMATCH"
            )
        )
    }

    /// The stable machine code carried in `data.code`, if any.
    pub fn stable_code(&self) -> Option<&str> {
        self.data.as_ref()?.get("code")?.as_str()
    }
}

impl From<rusqlite::Error> for WorkflowError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!(error = %e, "workflow store failure");
        WorkflowError::internal("internal workflow store error")
    }
}

impl From<serde_json::Error> for WorkflowError {
    fn from(e: serde_json::Error) -> Self {
        WorkflowError::internal(format!("encoding failure: {e}"))
    }
}
