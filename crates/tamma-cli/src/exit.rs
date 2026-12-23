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
    ExecutionFailed = 8,
    Governance = 9,
    Exhausted = 10,
    GateFailed = 11,
    Integrity = 12,
    /// A remote service (e.g. the Fast-decisions API) could not be reached.
    Network = 13,
    /// The OS keychain / credential store could not be used.
    Keychain = 14,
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
            Exit::ExecutionFailed => "execution_failed",
            Exit::Governance => "governance",
            Exit::Exhausted => "budget_exhausted",
            Exit::GateFailed => "gate_failed",
            Exit::Integrity => "integrity",
            Exit::Network => "network",
            Exit::Keychain => "keychain_unavailable",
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
    /// Daemon feature this command needs but the live daemon does not advertise.
    pub unsupported_feature: Option<String>,
    /// Machine code from the daemon's error `data.code` (e.g. `TASK.REVISION.CONFLICT`).
    pub daemon_code: Option<String>,
}

impl CliError {
    pub fn new(exit: Exit, message: impl Into<String>) -> Self {
        CliError {
            exit,
            message: message.into(),
            retryable: matches!(exit, Exit::Unavailable | Exit::Conflict),
            workflow_id: None,
            unsupported_feature: None,
            daemon_code: None,
        }
    }

    /// The live daemon does not advertise `feature`: an honest, non-retryable exit `5`.
    pub fn unsupported(feature: &str, what: &str) -> Self {
        let mut e = Self::new(
            Exit::Unavailable,
            format!(
                "{what} needs daemon feature `{feature}`, which this tammad does not advertise; \
                 upgrade tammad (see `tamma daemon status`)"
            ),
        );
        e.retryable = false;
        e.unsupported_feature = Some(feature.to_owned());
        e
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
        self.exit == Exit::Unavailable && !self.retryable && self.unsupported_feature.is_none()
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
        if let Some(f) = &self.unsupported_feature {
            error["category"] = json!("unsupported");
            error["feature"] = json!(f);
        }
        if let Some(c) = &self.daemon_code {
            error["daemonCode"] = json!(c);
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
                let daemon_code = rpc
                    .data
                    .as_ref()
                    .and_then(|d| d.get("code"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                let exit = daemon_code
                    .as_deref()
                    .and_then(exit_for_code)
                    .unwrap_or(exit);
                let message = match daemon_code.as_deref() {
                    Some("ROLES.NEEDS_RANKING") => needs_ranking_message(rpc.data.as_ref()),
                    _ => rpc.message.clone(),
                };
                let mut err = CliError::new(exit, message);
                if matches!(
                    daemon_code.as_deref(),
                    Some(
                        WORKFLOW_NOT_AVAILABLE
                            | CLIENT_UPDATE_REQUIRED
                            | "client_update_required"
                            | TAMMA_AI_CLIENT_UPDATE_REQUIRED
                            | PROTOCOL_UPDATE_REQUIRED
                    )
                ) {
                    err.retryable = false;
                }
                err.daemon_code = daemon_code;
                err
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

/// What to do when no accounts are chosen for some kind of work: Tamma never picks them.
fn needs_ranking_message(data: Option<&serde_json::Value>) -> String {
    let roles: Vec<&str> = data
        .and_then(|d| d.get("roles"))
        .and_then(serde_json::Value::as_array)
        .map(|r| r.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    let project = data
        .and_then(|d| d.get("project_id"))
        .and_then(serde_json::Value::as_str);
    let mut message = String::from(
        "No accounts are chosen for this work yet. Open Tamma → Settings → AI accounts → Roles \
         and choose which accounts do each kind of work",
    );
    if !roles.is_empty() {
        message.push_str(&format!(" (missing: {})", roles.join(", ")));
    }
    if let Some(project) = project {
        message.push_str(&format!(" for project `{project}`"));
    }
    message.push_str(", then try again.");
    message
}

/// The Brain client's own code for a locked or unavailable OS keychain
/// (`tamma_brain_client::KEYCHAIN_UNAVAILABLE`), as `auto_register_error` carries it.
pub const BRAIN_KEYCHAIN_UNAVAILABLE: &str = "BRAIN.KEYCHAIN_UNAVAILABLE";

/// Stable code when the Brain gateway holds back a workflow (`WORKFLOW.NOT_AVAILABLE`).
pub const WORKFLOW_NOT_AVAILABLE: &str = "WORKFLOW.NOT_AVAILABLE";
/// Stable codes when a Brain cell or gateway refuses a start because this Desktop needs updating.
pub const CLIENT_UPDATE_REQUIRED: &str = "BRAIN.CLIENT_UPDATE_REQUIRED";
pub const TAMMA_AI_CLIENT_UPDATE_REQUIRED: &str = "TAMMA_AI.CLIENT_UPDATE_REQUIRED";
pub const PROTOCOL_UPDATE_REQUIRED: &str = "PROTOCOL.UPDATE_REQUIRED";

/// Refines the exit code from a daemon machine code (design §9).
pub fn exit_for_code(code: &str) -> Option<Exit> {
    // A locked or unavailable OS keychain (the daemon's code, or the Brain client's own).
    if code == tammad::CODE_KEYCHAIN_UNAVAILABLE || code == BRAIN_KEYCHAIN_UNAVAILABLE {
        return Some(Exit::Keychain);
    }
    let family = code.split('.').next().unwrap_or_default();
    match family {
        "GOVERNANCE" => Some(Exit::Governance),
        "ENTITLEMENT" => Some(Exit::Auth),
        "CELL" => Some(Exit::Unavailable),
        "BRAIN" => match code {
            "BRAIN.NOT_SIGNED_IN"
            | "BRAIN.DEVICE_NOT_REGISTERED"
            | "BRAIN.UNAUTHORIZED"
            | "BRAIN.FORBIDDEN" => Some(Exit::Auth),
            "BRAIN.NOT_FOUND" => Some(Exit::NotFound),
            "BRAIN.UNREACHABLE" | "BRAIN.UNAVAILABLE" | "BRAIN.RATE_LIMITED" => {
                Some(Exit::Unavailable)
            }
            _ => None,
        },
        "BUDGET" | "QUOTA" => Some(Exit::Exhausted),
        "IMPORT" => Some(match code {
            "IMPORT.EXPORT_ID_CONFLICT" | "IMPORT.ID_COLLISION" => Exit::Conflict,
            _ => Exit::Integrity,
        }),
        _ if code.ends_with(".CONFLICT") => Some(Exit::Conflict),
        _ => None,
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
    fn daemon_codes_refine_exit_codes() {
        let cases = [
            ("GOVERNANCE.DENIED", Exit::Governance),
            ("BUDGET.RESERVE.DENIED", Exit::Exhausted),
            ("IMPORT.CHECKSUM_MISMATCH", Exit::Integrity),
            ("IMPORT.EXPORT_ID_CONFLICT", Exit::Conflict),
            ("TASK.REVISION.CONFLICT", Exit::Conflict),
            ("ENTITLEMENT.TAMMA_AI_REQUIRED", Exit::Auth),
            ("BRAIN.NOT_SIGNED_IN", Exit::Auth),
            ("CELL.UNAVAILABLE", Exit::Unavailable),
            ("DECISION.KEYCHAIN_UNAVAILABLE", Exit::Keychain),
            ("BRAIN.KEYCHAIN_UNAVAILABLE", Exit::Keychain),
        ];
        assert_eq!(
            BRAIN_KEYCHAIN_UNAVAILABLE,
            tamma_brain_client::KEYCHAIN_UNAVAILABLE
        );
        for (code, exit) in cases {
            let rpc = RpcError::new(ErrorCode::InvalidParams, "x")
                .with_data(serde_json::json!({ "code": code }));
            let err: CliError = ClientError::Rpc(rpc).into();
            assert_eq!(err.exit, exit, "{code}");
            assert_eq!(err.daemon_code.as_deref(), Some(code));
        }
        assert_eq!(exit_for_code("POLICY.DIAL.OUT_OF_RANGE"), None);

        assert_eq!(
            WORKFLOW_NOT_AVAILABLE,
            tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE
        );
        let held_rpc = RpcError::new(
            ErrorCode::Conflict,
            tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE_MESSAGE,
        )
        .with_data(serde_json::json!({
            "code": tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE,
            "status": 409,
        }));
        let held_err: CliError = ClientError::Rpc(held_rpc).into();
        assert_eq!(held_err.exit, Exit::Conflict);
        assert!(!held_err.retryable);
        assert_eq!(
            held_err.daemon_code.as_deref(),
            Some("WORKFLOW.NOT_AVAILABLE")
        );
        assert_eq!(held_err.message, "This flow is not available yet.");

        assert_eq!(
            CLIENT_UPDATE_REQUIRED,
            tamma_brain_client::error::CLIENT_UPDATE_REQUIRED
        );
        assert_eq!(
            PROTOCOL_UPDATE_REQUIRED,
            tamma_brain_client::error::PROTOCOL_UPDATE_REQUIRED
        );
        for (code, status) in [
            (CLIENT_UPDATE_REQUIRED, 422),
            (PROTOCOL_UPDATE_REQUIRED, 426),
            (TAMMA_AI_CLIENT_UPDATE_REQUIRED, 422),
        ] {
            let upd_rpc = RpcError::new(
                ErrorCode::Conflict,
                tamma_brain_client::error::CLIENT_UPDATE_REQUIRED_MESSAGE,
            )
            .with_data(serde_json::json!({ "code": code, "status": status }));
            let upd_err: CliError = ClientError::Rpc(upd_rpc).into();
            assert!(!upd_err.retryable, "{code} must be non-retryable");
            assert_eq!(upd_err.daemon_code.as_deref(), Some(code));
        }
    }

    #[test]
    fn a_missing_ranking_names_the_roles_page() {
        let rpc = RpcError::new(ErrorCode::Conflict, "x").with_data(serde_json::json!({
            "code": "ROLES.NEEDS_RANKING", "project_id": "shop", "roles": ["chat", "tester"]
        }));
        let err: CliError = ClientError::Rpc(rpc).into();
        assert_eq!(err.daemon_code.as_deref(), Some("ROLES.NEEDS_RANKING"));
        assert!(
            err.message.contains("Settings → AI accounts → Roles"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("missing: chat, tester"),
            "{}",
            err.message
        );
        assert!(err.message.contains("`shop`"), "{}", err.message);
    }

    #[test]
    fn unsupported_feature_is_not_a_protocol_mismatch() {
        let e = CliError::unsupported("saqr", "`tamma pair`");
        assert_eq!(e.exit, Exit::Unavailable);
        assert!(!e.retryable);
        assert!(!e.is_protocol_mismatch());
        let v = e.to_json();
        assert_eq!(v["error"]["category"], "unsupported");
        assert_eq!(v["error"]["feature"], "saqr");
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
