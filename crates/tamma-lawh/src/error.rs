//! Stable, sanitized errors.
//!
//! Every error carries a stable `code` and an HTTP-like status. Unknown and unauthorized
//! resources share one [`LawhError::not_found`] shape (same code, same message, no data) so a
//! caller cannot distinguish "does not exist" from "exists in another tenant / project".
//! Messages never contain credentials, content, search terms or private identifiers.

use serde_json::Value;

/// Error class (maps 1:1 onto an HTTP status and a JSON-RPC error kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// 400 — malformed or out-of-policy request.
    Invalid,
    /// 401 — missing, malformed, revoked or cross-class credential.
    Unauthenticated,
    /// 403 — visible resource, insufficient role.
    Forbidden,
    /// 404 — unknown **or unauthorized** resource.
    NotFound,
    /// 409 — base version / sequence / revision conflict.
    Conflict,
    /// 422 — content policy violation (secret scanner).
    Unprocessable,
    /// 500 — internal failure (details only in sanitized logs).
    Internal,
}

impl ErrorKind {
    pub fn status(self) -> u16 {
        match self {
            ErrorKind::Invalid => 400,
            ErrorKind::Unauthenticated => 401,
            ErrorKind::Forbidden => 403,
            ErrorKind::NotFound => 404,
            ErrorKind::Conflict => 409,
            ErrorKind::Unprocessable => 422,
            ErrorKind::Internal => 500,
        }
    }
}

/// A sanitized Lawh error.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct LawhError {
    pub kind: ErrorKind,
    pub code: &'static str,
    pub message: String,
    pub data: Option<Value>,
}

pub type Result<T> = std::result::Result<T, LawhError>;

impl LawhError {
    pub fn new(kind: ErrorKind, code: &'static str, message: impl Into<String>) -> Self {
        LawhError {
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

    pub fn status(&self) -> u16 {
        self.kind.status()
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, "LAWH.REQUEST.INVALID", message)
    }

    pub fn coded_invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, code, message)
    }

    /// The single shape for unknown and unauthorized resources.
    pub fn not_found() -> Self {
        Self::new(ErrorKind::NotFound, "LAWH.NOT_FOUND", "resource not found")
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Conflict, code, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Forbidden, "LAWH.ROLE.INSUFFICIENT", message)
    }

    pub fn unauthenticated(code: &'static str) -> Self {
        Self::new(
            ErrorKind::Unauthenticated,
            code,
            "credential rejected for this operation",
        )
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, "LAWH.INTERNAL", message)
    }
}

impl From<rusqlite::Error> for LawhError {
    fn from(e: rusqlite::Error) -> Self {
        // Log the class only: SQLite messages can echo bound values.
        let class = match &e {
            rusqlite::Error::SqliteFailure(f, _) => format!("{:?}", f.code),
            _ => "other".to_owned(),
        };
        tracing::error!(class, "lawh catalog failure");
        LawhError::internal("internal catalog error")
    }
}

impl From<serde_json::Error> for LawhError {
    fn from(_: serde_json::Error) -> Self {
        LawhError::internal("internal encoding error")
    }
}

impl From<std::io::Error> for LawhError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!(kind = ?e.kind(), "lawh storage failure");
        LawhError::internal("internal storage error")
    }
}
