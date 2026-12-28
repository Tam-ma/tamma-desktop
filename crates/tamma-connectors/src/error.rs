//! The crate's single error type: a JSON-RPC error code, a client-facing message (never a
//! secret or a signed URL) and optional structured data carrying a stable machine code in
//! `data.code` (`FORGE.HEAD_MISMATCH`, `GOVERNANCE.CONFIRMATION_REQUIRED`, ...).

use serde_json::{json, Value};
use tamma_core::ErrorCode;

/// A typed, client-facing failure.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct ConnectorError {
    pub code: ErrorCode,
    pub message: String,
    pub data: Option<Value>,
}

pub type Result<T> = std::result::Result<T, ConnectorError>;

/// Stable machine codes carried in `data.code`.
pub mod codes {
    pub const ACCOUNT_NOT_FOUND: &str = "CONNECTOR.ACCOUNT.NOT_FOUND";
    pub const ACCOUNT_AMBIGUOUS: &str = "CONNECTOR.ACCOUNT.AMBIGUOUS";
    pub const ACCOUNT_KIND: &str = "CONNECTOR.ACCOUNT.WRONG_KIND";
    pub const STALE_GENERATION: &str = "CONNECTOR.BINDING.STALE_GENERATION";
    pub const SCOPE_DENIED: &str = "CONNECTOR.SCOPE.DENIED";
    pub const AUTH_EXPIRED: &str = "CONNECTOR.AUTH.EXPIRED";
    pub const CLEANUP_FAILED: &str = "CONNECTOR.CLEANUP_FAILED";
    pub const UNSUPPORTED: &str = "CONNECTOR.UNSUPPORTED";
    pub const OFFLINE: &str = "CONNECTOR.OFFLINE";
    pub const THROTTLED: &str = "CONNECTOR.THROTTLED";
    pub const UNCERTAIN: &str = "CONNECTOR.UNCERTAIN";
    pub const REMOTE: &str = "CONNECTOR.REMOTE_ERROR";
    pub const IN_FLIGHT: &str = "CONNECTOR.MUTATION.IN_FLIGHT";
    pub const COMMAND_REUSE: &str = "CONNECTOR.COMMAND_ID_REUSE";
    pub const PARTIAL: &str = "CONNECTOR.SYNC.PARTIAL";
    pub const COMPLEXITY: &str = "CONNECTOR.COMPLEXITY_BUDGET";
    pub const GOV_CONFIRM: &str = "GOVERNANCE.CONFIRMATION_REQUIRED";
    pub const GOV_DENIED: &str = "GOVERNANCE.DENIED";
    pub const HEAD_MISMATCH: &str = "FORGE.HEAD_MISMATCH";
    pub const NOT_READY: &str = "FORGE.NOT_READY";
    pub const STALE_ANCHOR: &str = "FORGE.STALE_ANCHOR";
    pub const NOT_MERGEABLE: &str = "FORGE.NOT_MERGEABLE";
    /// A pull request this connector did not open (its description is not Tamma's to edit).
    pub const NOT_OWN_PR: &str = "FORGE.NOT_OWN_PR";
    /// A pull request that changed between the read and the write.
    pub const PR_CHANGED: &str = "FORGE.PR_CHANGED";
    /// A label the repository does not have.
    pub const LABEL_MISSING: &str = "FORGE.LABEL_MISSING";
    pub const STACK_CYCLE: &str = "STACK.CYCLE";
    pub const STACK_STALE: &str = "STACK.STALE_GENERATION";
    pub const STACK_DRIFT: &str = "STACK.DRIFT";
    pub const STACK_INVALID: &str = "STACK.INVALID";
    pub const RESTACK_CONFLICT: &str = "STACK.RESTACK_CONFLICT";
    pub const GIT_IDENTITY: &str = "STACK.GIT_IDENTITY_REQUIRED";
    pub const GIT_FAILED: &str = "STACK.GIT_FAILED";
    pub const PUBLISH_NOT_ACCEPTED: &str = "PUBLISH.NOT_ACCEPTED";
    pub const PUBLISH_CONFLICT: &str = "PUBLISH.REMOTE_CONFLICT";
    pub const PUBLISH_TOMBSTONED: &str = "PUBLISH.TOMBSTONED";
    pub const TRACKER_INVALID: &str = "TRACKER.FIELD_INVALID";
    pub const TRACKER_REQUIRED: &str = "TRACKER.FIELD_REQUIRED";
    pub const TRANSITION_UNAVAILABLE: &str = "TRACKER.TRANSITION_UNAVAILABLE";
    pub const JUICE_SIGN_IN: &str = "CONNECTOR.JUICE.SIGN_IN";
    pub const TRACKER_HIERARCHY: &str = "TRACKER.HIERARCHY_INVALID";
    /// A repository request targeting a repo not confirmed for the project (consent needed).
    pub const REPO_CONSENT_REQUIRED: &str = "CONNECTOR.REPO.CONSENT_REQUIRED";
    /// A repository request previously refused for this run.
    pub const REPO_DENIED: &str = "CONNECTOR.REPO.DENIED";
    /// A repository request returned an HTTP redirect (possible rename or transfer).
    pub const REPO_REDIRECT: &str = "CONNECTOR.REPO.REDIRECT";
    /// A repository's stable remote id did not match the confirmed repository id.
    pub const REPO_ID_MISMATCH: &str = "CONNECTOR.REPO.ID_MISMATCH";
}

impl From<tamma_secrets::SecretError> for ConnectorError {
    fn from(e: tamma_secrets::SecretError) -> Self {
        use tamma_secrets::SecretErrorKind as K;
        match e.kind {
            K::Invalid | K::Unsupported => ConnectorError::invalid(e.message),
            K::NotFound => {
                ConnectorError::coded(ErrorCode::NotFound, codes::AUTH_EXPIRED, e.message)
            }
            K::Unavailable => {
                ConnectorError::coded(ErrorCode::Internal, codes::AUTH_EXPIRED, e.message)
            }
        }
    }
}

impl ConnectorError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ConnectorError {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Merges extra fields into `data` (keeps `data.code`).
    pub fn with_detail(mut self, detail: Value) -> Self {
        let mut data = self.data.take().unwrap_or_else(|| json!({}));
        if let (Some(obj), Value::Object(extra)) = (data.as_object_mut(), detail) {
            for (k, v) in extra {
                if k == "code" {
                    obj.entry(k).or_insert(v);
                } else {
                    obj.insert(k, v);
                }
            }
        }
        self.data = Some(data);
        self
    }

    /// An error with a stable machine code in `data.code`.
    pub fn coded(code: ErrorCode, stable: &str, message: impl Into<String>) -> Self {
        Self::new(code, message).with_data(json!({ "code": stable }))
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    pub fn conflict(stable: &str, message: impl Into<String>) -> Self {
        Self::coded(ErrorCode::Conflict, stable, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::coded(ErrorCode::InvalidRequest, codes::UNSUPPORTED, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    /// The stable machine code carried in `data.code`, if any.
    pub fn stable_code(&self) -> Option<&str> {
        self.data.as_ref()?.get("code")?.as_str()
    }

    /// `true` when the remote side may or may not have applied an effect.
    pub fn is_uncertain(&self) -> bool {
        self.stable_code() == Some(codes::UNCERTAIN)
    }
}

impl From<rusqlite::Error> for ConnectorError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!(error = %e, "connector cache failure");
        ConnectorError::internal("internal connector cache error")
    }
}

impl From<serde_json::Error> for ConnectorError {
    fn from(e: serde_json::Error) -> Self {
        ConnectorError::internal(format!("encoding failure: {e}"))
    }
}

impl From<std::io::Error> for ConnectorError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!(error = %e, "connector I/O failure");
        ConnectorError::internal("internal connector I/O error")
    }
}

impl From<tamma_git::GitError> for ConnectorError {
    fn from(e: tamma_git::GitError) -> Self {
        let message = if e.is_client_facing() {
            e.to_string()
        } else {
            tracing::error!(error = %e, "stack git failure");
            "internal git error".to_owned()
        };
        let err = ConnectorError::new(e.code(), message);
        // A blocked secret keeps its own code and counts (never a name).
        match &e {
            tamma_git::GitError::SecretBlocked(b) => err.with_data(b.data()),
            tamma_git::GitError::RepositoryPrograms(_) => err
                .with_data(serde_json::json!({"code": tamma_git::error::REPOSITORY_PROGRAMS_CODE})),
            _ => err,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_details_keep_retry_classification_and_merge_other_fields() {
        let err = ConnectorError::conflict(codes::UNCERTAIN, "reply lost")
            .with_detail(json!({"attempt": 1}))
            .with_detail(json!({"code": codes::REMOTE, "attempt": 2}));
        assert!(err.is_uncertain());
        assert_eq!(
            err.data,
            Some(json!({"code": codes::UNCERTAIN, "attempt": 2}))
        );
    }
}
