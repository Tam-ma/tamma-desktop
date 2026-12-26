//! The crate's single error type: a JSON-RPC error code, a client-facing message (never a
//! secret, a credential or raw archive content) and optional structured data carrying a stable
//! machine code in `data.code` (`THREAD.DEPTH_EXCEEDED`, `IMPORT.SIGNATURE_INVALID`, ...).

use serde_json::{json, Value};
use tamma_core::ErrorCode;

/// A typed, client-facing failure.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct ThreadsError {
    pub code: ErrorCode,
    pub message: String,
    pub data: Option<Value>,
}

pub type Result<T> = std::result::Result<T, ThreadsError>;

/// Stable machine codes carried in `data.code`.
pub mod codes {
    pub const AGENT_TOKEN_INVALID: &str = "AGENT_TOKEN_INVALID";
    pub const AGENT_MESSAGING_DISABLED: &str = "AGENT_MESSAGING_DISABLED";
    pub const AGENT_SELF_SEND: &str = "AGENT_SELF_SEND";
    pub const AGENT_SELF_WAIT: &str = "AGENT_SELF_WAIT";
    pub const AGENT_HOP_LIMIT: &str = "AGENT_HOP_LIMIT";
    pub const AGENT_RATE_LIMITED: &str = "AGENT_RATE_LIMITED";
    pub const AGENT_MESSAGE_NEEDS_APPROVAL: &str = "AGENT_MESSAGE_NEEDS_APPROVAL";

    pub const COMMAND_REUSE: &str = "THREAD.COMMAND_ID_REUSE";
    pub const DEPTH: &str = "THREAD.DEPTH_EXCEEDED";
    pub const SCOPE: &str = "THREAD.SCOPE_MISMATCH";
    pub const AUTONOMY_FLOOR: &str = "THREAD.AUTONOMY_FLOOR";
    pub const TERMINAL: &str = "THREAD.TERMINAL";
    pub const FENCED: &str = "THREAD.CANCEL_FENCED";
    pub const STEER_UNSUPPORTED: &str = "THREAD.STEER_UNSUPPORTED";
    pub const STALE_GENERATION: &str = "THREAD.STALE_GENERATION";
    pub const WORKSPACE: &str = "THREAD.WORKSPACE_UNAVAILABLE";
    pub const NOT_REPO_ROOT: &str = "PROJECT.NOT_REPO_ROOT";
    pub const FOLDER_REFUSED: &str = "PROJECT.FOLDER_REFUSED";
    pub const GIT_UNREADABLE: &str = "PROJECT.GIT_UNREADABLE";
    pub const REPO_OUTSIDE_PROJECT: &str = "PROJECT.REPO_OUTSIDE";
    /// The project, or its folder, is no longer there.
    pub const PROJECT_GONE: &str = "PROJECT.GONE";
    pub const NOT_MERGEABLE: &str = "THREAD.NOT_MERGEABLE";
    pub const APPROVAL_STATE: &str = "THREAD.APPROVAL_NOT_PENDING";
    pub const CONCURRENCY: &str = "THREAD.ROLE_CONCURRENCY";
    pub const PROVIDERS: &str = "DELEGATION.PROVIDERS_UNAVAILABLE";
    pub const ADMISSION_DENIED: &str = "DELEGATION.ADMISSION_DENIED";
    pub const CI_DISPATCH: &str = "DELEGATION.CI_DISPATCH_FORBIDDEN";
    pub const PANEL_INDEPENDENCE: &str = "PANEL.INDEPENDENCE_INSUFFICIENT";
    pub const GOV_CONFIRM: &str = "GOVERNANCE.CONFIRMATION_REQUIRED";
    pub const GOV_DENIED: &str = "GOVERNANCE.DENIED";
    pub const CONFIG_INVALID: &str = "CONFIG.VALIDATION_FAILED";
    pub const CONFIG_STALE: &str = "CONFIG.STALE_GENERATION";
    pub const CONFIG_FLOOR: &str = "CONFIG.GOVERNANCE_FLOOR";
    pub const CONFIG_SECRET: &str = "CONFIG.SECRET_FORBIDDEN";
    pub const PROMPT_NOT_FOUND: &str = "PROMPT.NOT_FOUND";
    pub const PROMPT_UNKNOWN: &str = "PROMPT.UNKNOWN_ROLE_ACTION";
    pub const PROMPT_TEMPLATE: &str = "PROMPT.TEMPLATE_INVALID";
    /// The prompt store may still bring a prompt the stage needs: the stage waits for it.
    pub const PROMPT_DOWNLOADING: &str = "PROMPT.DOWNLOADING";
    /// A prompt's text is more than one IPC reply carries.
    pub const PROMPT_TOO_LARGE: &str = "PROMPT.TOO_LARGE";
    pub const IMPORT_FORMAT: &str = "IMPORT.UNSUPPORTED_FORMAT";
    pub const IMPORT_ARCHIVE: &str = "IMPORT.ARCHIVE_UNSAFE";
    pub const IMPORT_SIGNATURE: &str = "IMPORT.SIGNATURE_INVALID";
    pub const IMPORT_UNTRUSTED: &str = "IMPORT.UNTRUSTED_KEY";
    pub const IMPORT_CHECKSUM: &str = "IMPORT.CHECKSUM_MISMATCH";
    pub const IMPORT_SCHEMA: &str = "IMPORT.SCHEMA_INVALID";
    pub const IMPORT_SECRET: &str = "IMPORT.SECRET_MATERIAL";
    pub const IMPORT_LINEAGE: &str = "IMPORT.DANGLING_REFERENCE";
    pub const IMPORT_CONFLICT: &str = "IMPORT.EXPORT_ID_CONFLICT";
    pub const IMPORT_COLLISION: &str = "IMPORT.ID_COLLISION";
}

/// The field with the names of nested repositories that stopped a merge or a removal. Only for
/// Tamma Desktop on this computer: whoever answers anything else takes it out.
pub const NESTED: &str = "nested_repositories";

impl ThreadsError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ThreadsError {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Merges extra fields into `data`, reserving `data.code` for the stable machine code.
    pub fn with_detail(mut self, detail: Value) -> Self {
        let mut data = self.data.take().unwrap_or_else(|| json!({}));
        if let (Some(obj), Value::Object(extra)) = (data.as_object_mut(), detail) {
            for (k, v) in extra {
                if k != "code" {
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

    pub fn invalid_coded(stable: &str, message: impl Into<String>) -> Self {
        Self::coded(ErrorCode::InvalidParams, stable, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    pub fn conflict(stable: &str, message: impl Into<String>) -> Self {
        Self::coded(ErrorCode::Conflict, stable, message)
    }

    pub fn denied(message: impl Into<String>) -> Self {
        Self::coded(ErrorCode::InvalidRequest, codes::SCOPE, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    /// The stable machine code carried in `data.code`, if any.
    pub fn stable_code(&self) -> Option<&str> {
        self.data.as_ref()?.get("code")?.as_str()
    }
}

impl From<rusqlite::Error> for ThreadsError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!(error = %e, "thread store failure");
        ThreadsError::internal("internal thread store error")
    }
}

impl From<serde_json::Error> for ThreadsError {
    fn from(e: serde_json::Error) -> Self {
        ThreadsError::internal(format!("encoding failure: {e}"))
    }
}

impl From<std::io::Error> for ThreadsError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!(error = %e, "thread runtime I/O failure");
        ThreadsError::internal("internal thread runtime I/O error")
    }
}

impl From<tamma_git::GitError> for ThreadsError {
    fn from(e: tamma_git::GitError) -> Self {
        let message = if e.is_client_facing() {
            e.to_string()
        } else {
            tracing::error!(error = %e, "thread workspace git failure");
            "internal git error".to_owned()
        };
        // A blocked secret keeps its own code and counts (never a name).
        let mut data = match &e {
            tamma_git::GitError::SecretBlocked(b) => b.data(),
            // Only the person can allow them, so it keeps its own code too.
            tamma_git::GitError::RepositoryPrograms(_) => {
                json!({"code": tamma_git::error::REPOSITORY_PROGRAMS_CODE})
            }
            _ => json!({"code": codes::WORKSPACE}),
        };
        if let Some(nested) = e.nested() {
            data[NESTED] = json!(nested);
        }
        ThreadsError::new(e.code(), message).with_data(data)
    }
}

impl From<tamma_providers::HubError> for ThreadsError {
    fn from(e: tamma_providers::HubError) -> Self {
        let mut err = ThreadsError::new(e.code, e.message);
        err.data = e.data;
        err
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names go in their own field, for whoever answers to show or take out; the message,
    /// which can reach a model, has none.
    #[test]
    fn a_merge_refused_for_nested_repositories_names_them_in_the_data_only() {
        let nested = vec!["vendored".into()];
        let e = ThreadsError::from(tamma_git::GitError::ParentNested(nested));
        assert!(!e.message.contains("vendored"), "{}", e.message);
        assert_eq!(
            e.data.unwrap(),
            json!({"code": codes::WORKSPACE, (NESTED): "\"vendored\""})
        );
    }

    #[test]
    fn merging_details_reserves_the_machine_code() {
        let detail = json!({"code": "detail", "generation": 2});
        let coded =
            ThreadsError::conflict(codes::TERMINAL, "already ended").with_detail(detail.clone());
        let uncoded = ThreadsError::invalid("invalid").with_detail(detail);

        assert_eq!(coded.stable_code(), Some(codes::TERMINAL));
        assert_eq!(coded.data.unwrap()["generation"], 2);
        assert_eq!(uncoded.data.unwrap(), json!({"generation": 2}));
    }
}
