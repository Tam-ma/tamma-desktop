//! User-session and peer-PID enforcement for governance, policy, approval and consent RPCs.
//!
//! Governance mutations (autonomy dial, policy overrides, approval decisions, config/consent
//! writes, Fast-decisions credentials, and `confirmed: true` human-gate overrides) are accepted
//! ONLY from a verified **USER session**:
//!
//! 1. **Desktop capability session**: presents the per-launch 256-bit capability secret that
//!    Desktop delivered at daemon startup (via `--user-session-stdin`) or obtained in-process.
//!    The secret is never written to disk and never placed in any child-process environment.
//! 2. **Interactive CLI TTY session**: `tamma` CLI after explicit interactive confirmation on a
//!    real controlling terminal (`/dev/tty` on Unix, `CONIN$` on Windows). On Unix the daemon
//!    independently verifies from kernel credentials that the peer PID has a controlling TTY,
//!    runs the `tamma` executable, is not traced/injected, and is not descended from any
//!    provider/agent process launched by the daemon.
//!
//! As defence in depth, every governance mutation ALSO checks the caller's peer PID
//! (`SO_PEERCRED` on Linux, `LOCAL_PEEREPID`/`LOCAL_PEERPID` on macOS) and refuses any caller
//! equal to or descended from a provider/agent process launched by `tammad`.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_core::{ErrorCode, UserSessionAuth};

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;

/// Plain error code returned when a caller without a user session invokes a governance mutation.
pub const CODE_USER_SESSION_REQUIRED: &str = "GOVERNANCE.USER_SESSION_REQUIRED";
/// Plain error code returned when a provider/agent process (or any descendant) invokes a governance mutation.
pub const CODE_AGENT_FORBIDDEN: &str = "GOVERNANCE.AGENT_FORBIDDEN";

/// Verified user-session state attached to one IPC connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UserSessionKind {
    /// Ordinary local IPC peer (cannot mutate governance/policy/approvals).
    #[default]
    None,
    /// Desktop app verified via the daemon's per-launch capability secret.
    DesktopCapability,
    /// Interactive `tamma` CLI verified with a real controlling TTY and non-agent ancestry.
    CliTty,
}

/// Per-launch capability secret held in memory by `tammad` and Desktop.
///
/// Never logged, never serialized to disk, never placed in any child-process environment, and
/// `Debug` is redacted.
#[derive(Clone)]
pub struct UserSessionSecret(Arc<str>);

impl std::fmt::Debug for UserSessionSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserSessionSecret(<redacted>)")
    }
}

impl UserSessionSecret {
    /// Generates a fresh 256-bit random hex capability secret from the OS RNG.
    pub fn generate() -> Self {
        let minted = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        UserSessionSecret(Arc::from(minted))
    }

    /// Parses a caller-supplied capability secret (e.g. from `--user-session-stdin`).
    pub fn from_raw(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let valid = trimmed.len() >= 32
            && trimmed.len() <= 256
            && trimmed.bytes().all(|b| b.is_ascii_alphanumeric());
        if !valid {
            return Err(
                "user session capability secret must be 32-256 ASCII alphanumeric chars".into(),
            );
        }
        Ok(UserSessionSecret(Arc::from(trimmed.to_owned())))
    }

    /// Raw capability secret string for in-process callers (tests and Desktop bootstrap).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison against a presented capability secret.
    pub fn verifies(&self, presented: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), presented.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

/// Evaluates an optional `user_session` proof presented during `daemon.hello`.
pub(crate) async fn authenticate_hello(
    state: &ServerState,
    peer: &Peer,
    client_name: &str,
    auth: Option<&UserSessionAuth>,
) -> UserSessionKind {
    let Some(auth) = auth else {
        return UserSessionKind::None;
    };
    if !peer.principal.as_str().starts_with("local-uid:") {
        return UserSessionKind::None;
    }
    let extra = state.extra_agent_pids_snapshot();
    if let Some(pid) = peer.pid {
        let is_agent = tokio::task::spawn_blocking(move || is_agent_descendant(pid, &extra))
            .await
            .unwrap_or(true);
        if is_agent {
            return UserSessionKind::None;
        }
    }
    match auth {
        UserSessionAuth::Capability { secret } => {
            if state.user_session_secret.verifies(secret) {
                UserSessionKind::DesktopCapability
            } else {
                UserSessionKind::None
            }
        }
        UserSessionAuth::CliTty => {
            if verify_cli_tty_peer(peer, client_name).await {
                UserSessionKind::CliTty
            } else {
                UserSessionKind::None
            }
        }
    }
}

/// Returns `Some(human_action_description)` when `(method, params)` mutates governance,
/// policy, overrides, approval decisions, or Fast-decisions / workflow consent and therefore
/// requires a verified USER session.
pub(crate) fn required_action(method: &str, raw: Option<&Value>) -> Option<&'static str> {
    match method {
        "governance.dial.set" => Some("change the automation level or policy overrides"),
        "task.respond" => Some("respond to approval tasks"),
        "orc.approve_start" => Some("approve workflow starts"),
        "provider.turn.approval.respond" => Some("respond to tool approvals"),
        "thread.respond" => Some("respond to thread approvals"),
        "thread.delegate" if has_confirmed_flag(raw) => Some("confirm a human-gated delegation"),
        "config.set_local" | "config.reset_section" => {
            Some("change configuration or consent settings")
        }
        "decision.key.set" | "decision.key.clear" => Some("change Fast-decisions credentials"),
        "brain.workflow_consent" => Some("grant cloud workflow consent"),
        "remote.config.set" => Some("change remote access settings"),
        "device.pair.approve" => Some("approve remote device pairing"),
        "lawh.decision_answer" | "reading_room.decision_answer" => {
            Some("answer approval decisions")
        }
        "command.submit" if submit_contains_governance_event(raw) => {
            Some("submit governance or approval events")
        }
        m if super::connectors::handles(m) && has_confirmed_flag(raw) => {
            Some("confirm a human-gated connector action")
        }
        _ => None,
    }
}

fn has_confirmed_flag(raw: Option<&Value>) -> bool {
    raw.and_then(|v| v.get("confirmed"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn submit_contains_governance_event(raw: Option<&Value>) -> bool {
    let Some(events) = raw.and_then(|v| v.get("events")).and_then(Value::as_array) else {
        return false;
    };
    events.iter().any(|ev| {
        let ty = ev.get("type").and_then(Value::as_str).unwrap_or("");
        ty.starts_with("POLICY.")
            || ty.starts_with("ACTION.POLICY.")
            || ty.starts_with("APPROVAL.RESPOND.")
            || ty.starts_with("TASK.GATE.")
    })
}

/// Enforces both Layer 3 (peer PID ancestry check) and Layer 1 (verified USER session)
/// for any governance/policy/approval-changing IPC call.
pub(crate) async fn enforce_if_required(
    state: &ServerState,
    peer: &Peer,
    method: &str,
    raw: Option<&Value>,
) -> Result<(), RpcError> {
    let Some(action) = required_action(method, raw) else {
        return Ok(());
    };
    if let Some(pid) = peer.pid {
        let extra = state.extra_agent_pids_snapshot();
        let is_agent = tokio::task::spawn_blocking(move || is_agent_descendant(pid, &extra))
            .await
            .unwrap_or(true);
        if is_agent {
            tracing::warn!(
                peer_pid = pid,
                method,
                "refusing governance mutation from a provider/agent descendant process"
            );
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                format!("agent sessions cannot {action}"),
            )
            .with_data(json!({"code": CODE_AGENT_FORBIDDEN})));
        }
    }
    match peer.user_session {
        UserSessionKind::DesktopCapability => Ok(()),
        UserSessionKind::CliTty => {
            #[cfg(unix)]
            {
                let Some(pid) = peer.pid else {
                    return Err(user_session_required(action));
                };
                let ok = tokio::task::spawn_blocking(move || peer_has_controlling_tty(pid))
                    .await
                    .unwrap_or(false);
                if !ok {
                    return Err(user_session_required(action));
                }
            }
            Ok(())
        }
        UserSessionKind::None => Err(user_session_required(action)),
    }
}

fn user_session_required(action: &str) -> RpcError {
    RpcError::new(
        ErrorCode::InvalidRequest,
        format!(
            "only you can {action} (requires Tamma Desktop or an interactive `tamma` CLI confirmation)"
        ),
    )
    .with_data(json!({"code": CODE_USER_SESSION_REQUIRED}))
}

/// Verifies that a `CliTty` peer is genuinely the `tamma` CLI running on a real controlling
/// terminal and not an untrusted script or agent.
async fn verify_cli_tty_peer(peer: &Peer, client_name: &str) -> bool {
    if client_name != "tamma-cli" {
        return false;
    }
    #[cfg(unix)]
    {
        let Some(pid) = peer.pid else {
            return false;
        };
        tokio::task::spawn_blocking(move || {
            if super::native::peer_tampered(pid) {
                return false;
            }
            if !peer_has_controlling_tty(pid) {
                return false;
            }
            if peer_has_agent_env(pid) {
                return false;
            }
            let Some(exe) = super::native::peer_executable(pid) else {
                return false;
            };
            is_tamma_cli_executable(&exe)
        })
        .await
        .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        // Under workspace `unsafe_code = "forbid"`, NamedPipeServer cannot call
        // GetNamedPipeClientProcessId directly; Windows relies on the CLI's CONIN$ TTY
        // confirmation, TAMMA_AGENT_SESSION marker refusal, and the approval classifier.
        let _ = peer;
        true
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = peer;
        false
    }
}

#[cfg(unix)]
fn is_tamma_cli_executable(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == "tamma"
        || (lower.starts_with("tamma-")
            && lower != "tamma-desktop"
            && !lower.starts_with("tamma-desktop-"))
}

/// Returns `true` when `pid` is a tracked provider/agent process or descends from one.
pub(crate) fn is_agent_descendant(pid: u32, extra_agent_pids: &HashSet<u32>) -> bool {
    let mut tracked = tamma_core::agent_pids::snapshot();
    tracked.extend(extra_agent_pids.iter().copied());
    if tracked.is_empty() {
        return false;
    }
    if tracked.contains(&pid) {
        return true;
    }
    ancestry_intersects(pid, &tracked)
}

#[cfg(target_os = "linux")]
fn ancestry_intersects(pid: u32, tracked: &HashSet<u32>) -> bool {
    let mut cur = pid;
    for _ in 0..64 {
        let Some(ppid) = linux_ppid(cur) else {
            return false;
        };
        if ppid <= 1 || ppid == cur {
            return false;
        }
        if tracked.contains(&ppid) {
            return true;
        }
        cur = ppid;
    }
    false
}

#[cfg(target_os = "linux")]
fn linux_stat_fields(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = raw.rsplit_once(')')?.1;
    Some(after_comm.split_whitespace().map(str::to_owned).collect())
}

#[cfg(target_os = "linux")]
fn linux_ppid(pid: u32) -> Option<u32> {
    // Fields after `(comm)`: 0=state, 1=ppid, 2=pgrp, 3=session, 4=tty_nr
    linux_stat_fields(pid)?.get(1)?.parse().ok()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn ancestry_intersects(pid: u32, tracked: &HashSet<u32>) -> bool {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .output()
    else {
        // Fail closed when a provider process is active and ps cannot be inspected.
        return true;
    };
    if !out.status.success() {
        return true;
    }
    let mut parents = std::collections::HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut it = line.split_whitespace();
        if let (Some(p), Some(pp)) = (
            it.next().and_then(|s| s.parse::<u32>().ok()),
            it.next().and_then(|s| s.parse::<u32>().ok()),
        ) {
            parents.insert(p, pp);
        }
    }
    let mut cur = pid;
    for _ in 0..64 {
        let Some(&ppid) = parents.get(&cur) else {
            return false;
        };
        if ppid <= 1 || ppid == cur {
            return false;
        }
        if tracked.contains(&ppid) {
            return true;
        }
        cur = ppid;
    }
    false
}

#[cfg(not(unix))]
fn ancestry_intersects(_pid: u32, _tracked: &HashSet<u32>) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn peer_has_controlling_tty(pid: u32) -> bool {
    // Field 4 after `(comm)` is tty_nr; 0 means no controlling terminal.
    linux_stat_fields(pid)
        .and_then(|f| f.get(4)?.parse::<i64>().ok())
        .is_some_and(|tty_nr| tty_nr != 0)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn peer_has_controlling_tty(pid: u32) -> bool {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "tty=", "-p", &pid.to_string()])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let tty = String::from_utf8_lossy(&out.stdout);
    let tty = tty.trim();
    !tty.is_empty() && tty != "??" && tty != "?"
}

#[cfg(target_os = "linux")]
fn peer_has_agent_env(pid: u32) -> bool {
    let prefix = format!("{}=", tamma_core::AGENT_SESSION_ENV);
    std::fs::read(format!("/proc/{pid}/environ"))
        .map(|env| {
            env.split(|b| *b == 0)
                .any(|kv| kv.starts_with(prefix.as_bytes()))
        })
        .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn peer_has_agent_env(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_verifies_and_redacts_debug() {
        let s = UserSessionSecret::generate();
        assert!(s.verifies(s.as_str()));
        assert!(!s.verifies("wrong"));
        assert!(!format!("{s:?}").contains(s.as_str()));
    }

    #[test]
    fn required_action_covers_all_governance_mutations() {
        for method in [
            "governance.dial.set",
            "task.respond",
            "orc.approve_start",
            "provider.turn.approval.respond",
            "thread.respond",
            "config.set_local",
            "config.reset_section",
            "decision.key.set",
            "decision.key.clear",
            "brain.workflow_consent",
            "remote.config.set",
            "device.pair.approve",
            "lawh.decision_answer",
            "reading_room.decision_answer",
        ] {
            assert!(
                required_action(method, None).is_some(),
                "{method} must require a user session"
            );
        }
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "APPROVAL.RESPOND.COMPLETED"}]}))
        )
        .is_some());
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "ACTION.POLICY.UPDATED"}]}))
        )
        .is_some());
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "POLICY.AUTONOMY.CHANGED"}]}))
        )
        .is_some());
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "WORKFLOW.START.COMPLETED"}]}))
        )
        .is_none());
        assert!(required_action("forge.pr.merge", Some(&json!({"confirmed": true}))).is_some());
        assert!(required_action("forge.pr.merge", Some(&json!({"confirmed": false}))).is_none());
        assert!(required_action("thread.delegate", Some(&json!({"confirmed": true}))).is_some());
        assert!(required_action("thread.delegate", Some(&json!({}))).is_none());

        for readonly in [
            "governance.dial.get",
            "governance.policy.check",
            "daemon.status",
            "task.inbox",
            "config.resolve",
            "decision.key.check",
        ] {
            assert!(
                required_action(readonly, None).is_none(),
                "{readonly} must remain readable without a user session"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn detects_descendant_of_tracked_parent_pid() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let mut extra = HashSet::new();
        extra.insert(std::process::id());
        assert!(is_agent_descendant(child_pid, &extra));
        let _ = child.kill();
        let _ = child.wait();
    }
}
