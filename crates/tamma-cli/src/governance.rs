//! CLI-side defence-in-depth for governance, policy, approval and consent mutations.
//!
//! Governance changes can NEVER be applied directly by the CLI (there is no `CliTty` authority
//! in `tammad`). Instead:
//! 1. If `TAMMA_AGENT_SESSION` is present in the environment, governance commands are refused
//!    immediately — regardless of whether a TTY is attached.
//! 2. `tamma dial <n>` requires a real interactive TTY (`stdin` and `stdout` both terminals) and
//!    creates a pending change-request approval card in `tammad` that only the Tamma Desktop app
//!    (holding its per-launch capability secret) can Allow or Deny.
//! 3. Direct approval/config/consent/trust mutations from the CLI are refused with a clear
//!    message directing the user to confirm them in Tamma Desktop.

use std::io::IsTerminal;

use crate::exit::{CliError, Exit};

/// Plain error code when `TAMMA_AGENT_SESSION` is present.
pub const CODE_AGENT_FORBIDDEN: &str = tammad::CODE_AGENT_FORBIDDEN;
/// Plain error code when a governance action requires Tamma Desktop.
pub const CODE_USER_SESSION_REQUIRED: &str = tammad::CODE_USER_SESSION_REQUIRED;
/// Plain error code when stdin/stdout is not a TTY.
pub const CODE_TTY_REQUIRED: &str = "GOVERNANCE.TTY_REQUIRED";

/// Returns `true` when this CLI process carries the daemon's agent-session marker env var.
pub fn is_agent_session() -> bool {
    std::env::var_os(tamma_core::AGENT_SESSION_ENV).is_some_and(|v| !v.is_empty())
}

fn governance_err(code: &str, message: impl Into<String>) -> CliError {
    let mut err = CliError::new(Exit::Governance, message);
    err.daemon_code = Some(code.to_owned());
    err.retryable = false;
    err
}

/// Ensures this CLI invocation is not inside an agent session and is attached to a real
/// interactive TTY before submitting a pending governance change request for Tamma Desktop.
pub fn ensure_interactive_request() -> Result<(), CliError> {
    if is_agent_session() {
        return Err(governance_err(
            CODE_AGENT_FORBIDDEN,
            "governance commands cannot run inside an agent session",
        ));
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(governance_err(
            CODE_TTY_REQUIRED,
            "changing governance settings from the CLI requires an interactive terminal (TTY)",
        ));
    }
    Ok(())
}

/// Refuses an approval answer from inside an agent session before anything is sent (the
/// daemon refuses agent processes too).
pub fn refuse_agent_session(action: &str) -> Result<(), CliError> {
    if is_agent_session() {
        return Err(governance_err(
            CODE_AGENT_FORBIDDEN,
            format!("agent sessions cannot {action}"),
        ));
    }
    Ok(())
}

/// Refuses direct governance/approval/trust mutations from the CLI and directs the user to
/// confirm them in Tamma Desktop.
pub fn require_desktop_app(action: &str) -> Result<(), CliError> {
    if is_agent_session() {
        return Err(governance_err(
            CODE_AGENT_FORBIDDEN,
            "governance commands cannot run inside an agent session",
        ));
    }
    Err(governance_err(
        CODE_USER_SESSION_REQUIRED,
        format!("only Tamma Desktop can {action} — confirm this in the Tamma Desktop app"),
    ))
}
