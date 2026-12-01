//! CLI-side defence-in-depth for governance, policy, approval and consent mutations.
//!
//! 1. If `TAMMA_AGENT_SESSION` is present in the environment, governance commands are refused
//!    immediately — regardless of whether a TTY is attached.
//! 2. Both stdin and stdout must be real terminals (`IsTerminal`), so piped/scripted invocations
//!    (including `echo y | tamma dial 100`) are refused.
//! 3. Confirmation is prompted and read directly from the controlling terminal (`/dev/tty` on
//!    Unix, `CONIN$` / `CONOUT$` on Windows), defaulting to No on empty input or EOF.

use std::io::{BufRead, BufReader, IsTerminal, Write};

use crate::exit::{CliError, Exit};

/// Plain error code when `TAMMA_AGENT_SESSION` is present.
pub const CODE_AGENT_FORBIDDEN: &str = tammad::CODE_AGENT_FORBIDDEN;
/// Plain error code when stdin/stdout or the controlling terminal is not a TTY.
pub const CODE_TTY_REQUIRED: &str = "GOVERNANCE.TTY_REQUIRED";
/// Plain error code when the user declines or cancels interactive confirmation.
pub const CODE_CONFIRMATION_DECLINED: &str = "GOVERNANCE.CONFIRMATION_DECLINED";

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

/// Ensures this CLI invocation is a real interactive user session (not an agent session, and
/// attached to a real TTY) and obtains explicit `[y/N]` confirmation read from `/dev/tty`
/// (Unix) or `CONIN$` (Windows).
pub fn confirm_governance_change(prompt: &str) -> Result<(), CliError> {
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
    let answer = read_tty_confirmation(prompt)?;
    if matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
        Ok(())
    } else {
        Err(governance_err(
            CODE_CONFIRMATION_DECLINED,
            "cancelled; no governance change was made",
        ))
    }
}

#[cfg(unix)]
fn read_tty_confirmation(prompt: &str) -> Result<String, CliError> {
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| {
            governance_err(
                CODE_TTY_REQUIRED,
                "cannot open /dev/tty; changing governance settings requires a real terminal",
            )
        })?;
    write!(tty, "{prompt} [y/N] ").map_err(|e| {
        governance_err(
            CODE_TTY_REQUIRED,
            format!("cannot write confirmation prompt to /dev/tty: {e}"),
        )
    })?;
    tty.flush().map_err(|e| {
        governance_err(
            CODE_TTY_REQUIRED,
            format!("cannot flush confirmation prompt to /dev/tty: {e}"),
        )
    })?;
    let mut reader = BufReader::new(tty);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| {
        governance_err(
            CODE_TTY_REQUIRED,
            format!("cannot read confirmation from /dev/tty: {e}"),
        )
    })?;
    Ok(line)
}

#[cfg(windows)]
fn read_tty_confirmation(prompt: &str) -> Result<String, CliError> {
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .open("CONOUT$")
        .map_err(|_| {
            governance_err(
                CODE_TTY_REQUIRED,
                "cannot open CONOUT$; changing governance settings requires a real console",
            )
        })?;
    write!(out, "{prompt} [y/N] ").map_err(|e| {
        governance_err(
            CODE_TTY_REQUIRED,
            format!("cannot write confirmation prompt to CONOUT$: {e}"),
        )
    })?;
    out.flush().map_err(|e| {
        governance_err(
            CODE_TTY_REQUIRED,
            format!("cannot flush confirmation prompt to CONOUT$: {e}"),
        )
    })?;
    let input = std::fs::OpenOptions::new()
        .read(true)
        .open("CONIN$")
        .map_err(|_| {
            governance_err(
                CODE_TTY_REQUIRED,
                "cannot open CONIN$; changing governance settings requires a real console",
            )
        })?;
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| {
        governance_err(
            CODE_TTY_REQUIRED,
            format!("cannot read confirmation from CONIN$: {e}"),
        )
    })?;
    Ok(line)
}

#[cfg(not(any(unix, windows)))]
fn read_tty_confirmation(_prompt: &str) -> Result<String, CliError> {
    Err(governance_err(
        CODE_TTY_REQUIRED,
        "interactive TTY confirmation is unsupported on this platform",
    ))
}
