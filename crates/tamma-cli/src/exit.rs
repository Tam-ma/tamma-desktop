//! Exit codes and the structured CLI error (design §9).
//!
//! Human output, JSON output, stderr and the process exit code are separate contracts: every
//! failure carries a stable numeric code, a machine `category`, and a `retryable` hint.

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tammad::ClientError;

/// Version of every `--json` result and error object.
pub const JSON_SCHEMA_VERSION: u32 = 1;

/// Documented process exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Ok = 0,
    Internal = 1,
    Usage = 2,
    Config = 3,
    Auth = 4,
    Unavailable = 5,
    NotFound = 6,
    Conflict = 7,
    Governance = 9,
    Interrupted = 130,
}

impl Exit {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn category(self) -> &'static str {
        match self {
            Exit::Ok => "ok",
            Exit::Internal => "internal",
            Exit::Usage => "usage",
            Exit::Config => "config",
            Exit::Auth => "auth",
            Exit::Unavailable => "daemon_unavailable",
            Exit::NotFound => "not_found",
            Exit::Conflict => "conflict",
            Exit::Governance => "governance",
            Exit::Interrupted => "interrupted",
        }
    }
}

/// A failed command.
#[derive(Debug, Clone, PartialEq)]
pub struct CliError {
    pub exit: Exit,
    pub message: String,
    pub retryable: bool,
    pub workflow_id: Option<String>,
}

impl CliError {
    pub fn new(exit: Exit, message: impl Into<String>) -> Self {
        CliError {
            exit,
            message: message.into(),
            retryable: matches!(exit, Exit::Unavailable | Exit::Conflict),
            workflow_id: None,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(Exit::Usage, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(Exit::Unavailable, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Exit::Internal, message)
    }

    /// A live daemon answered with an incompatible protocol version.
    pub fn is_protocol_mismatch(&self) -> bool {
        self.exit == Exit::Unavailable && !self.retryable
    }

    pub fn with_workflow(mut self, workflow_id: &str) -> Self {
        self.workflow_id = Some(workflow_id.to_owned());
        self
    }

    /// The `--json` error object.
    pub fn to_json(&self) -> Value {
        let mut error = json!({
            "code": self.exit.code(),
            "category": self.exit.category(),
            "message": self.message,
            "retryable": self.retryable,
        });
        if let Some(wf) = &self.workflow_id {
            error["workflowId"] = json!(wf);
        }
        json!({"schema_version": JSON_SCHEMA_VERSION, "ok": false, "error": error})
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

/// Maps a daemon/transport failure onto the exit-code table.
impl From<ClientError> for CliError {
    fn from(e: ClientError) -> Self {
        match &e {
            ClientError::Rpc(rpc) => {
                let exit = match rpc.kind() {
                    Some(ErrorCode::ProtocolMismatch) => {
                        let mut err = CliError::unavailable(format!(
                            "tammad speaks an incompatible protocol ({}); upgrade tamma and tammad \
                             together",
                            rpc.message
                        ));
                        // Retrying cannot help, and a live daemon must never get a sibling.
                        err.retryable = false;
                        return err;
                    }
                    Some(ErrorCode::NotFound) => Exit::NotFound,
                    Some(ErrorCode::Conflict) | Some(ErrorCode::CommandIdReuse) => Exit::Conflict,
                    Some(ErrorCode::InvalidParams) | Some(ErrorCode::InvalidRequest) => Exit::Usage,
                    Some(ErrorCode::Overloaded)
                    | Some(ErrorCode::ShuttingDown)
                    | Some(ErrorCode::HelloRequired) => Exit::Unavailable,
                    _ => Exit::Internal,
                };
                CliError::new(exit, rpc.message.clone())
            }
            ClientError::Io(_) | ClientError::Closed | ClientError::Timeout => {
                CliError::unavailable(format!("lost connection to tammad: {e}"))
            }
            ClientError::Frame(_) | ClientError::Json(_) => {
                CliError::internal(format!("unexpected daemon response: {e}"))
            }
        }
    }
}

impl From<tamma_core::CoreError> for CliError {
    fn from(e: tamma_core::CoreError) -> Self {
        CliError::new(Exit::Config, e.to_string())
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError::internal(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tammad::ipc::rpc::RpcError;

    #[test]
    fn rpc_errors_map_to_exit_codes() {
        let cases = [
            (ErrorCode::ProtocolMismatch, Exit::Unavailable),
            (ErrorCode::NotFound, Exit::NotFound),
            (ErrorCode::Conflict, Exit::Conflict),
            (ErrorCode::CommandIdReuse, Exit::Conflict),
            (ErrorCode::InvalidParams, Exit::Usage),
            (ErrorCode::Overloaded, Exit::Unavailable),
            (ErrorCode::Internal, Exit::Internal),
        ];
        for (code, exit) in cases {
            let err: CliError = ClientError::Rpc(RpcError::new(code, "x")).into();
            assert_eq!(err.exit, exit, "{code:?}");
        }
        let closed: CliError = ClientError::Closed.into();
        assert_eq!(closed.exit, Exit::Unavailable);
        assert!(closed.retryable);
    }

    #[test]
    fn json_error_contract() {
        let v = CliError::new(Exit::NotFound, "no such workflow")
            .with_workflow("wf-1")
            .to_json();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], 6);
        assert_eq!(v["error"]["category"], "not_found");
        assert_eq!(v["error"]["retryable"], false);
        assert_eq!(v["error"]["workflowId"], "wf-1");
    }
}
