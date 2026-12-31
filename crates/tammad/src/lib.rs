//! `tammad` — the headless TammaDesktop daemon.
//!
//! * [`lock`] — single-instance advisory lock + `daemon.pid` attach metadata.
//! * [`ipc`] — 1 MiB-bounded length-prefixed framing, JSON-RPC 2.0 routing, Unix socket /
//!   Windows Named Pipe transports.
//! * [`daemon`] — bootstrap, accept loop and graceful drain.
//! * [`client`] — async protocol client.
//! * [`logging`] — redacted, budgeted structured JSON logs.
//! * [`parent_watch`] — a Desktop-launched daemon stops when its app is gone.
#![cfg_attr(test, allow(clippy::disallowed_types))]
#![deny(unsafe_code)]

mod act_sink;
pub mod blocks_v1_executor;
pub mod blocks_v1_loop;
mod brain_devruns;
mod brain_exec;
pub use brain_exec::{
    brain_call_keys_manifest, SUPPORTED_CALL_TYPES, SUPPORTED_DEVRUN_CALL_TYPES,
    SUPPORTED_DEVRUN_GIT_ACTION_KEYS, SUPPORTED_GIT_ACTION_KEYS, SUPPORTED_MCP_TOOLS,
    SUPPORTED_REQUIREMENTS_CALL_TYPES, SUPPORTED_TRACKER_ACTION_KEYS, SUPPORTED_VERIFY_GATE_CHECKS,
    UNSUPPORTED_CALL_TYPES,
};
mod brain_keychain;
mod brain_requirements;
pub mod client;
pub mod daemon;
pub mod flow_roles;
pub mod flow_store;
mod github_host;
mod handoff_host;
pub mod ipc;
pub mod lock;
pub mod logging;
#[cfg(target_os = "macos")]
pub mod macos_tmpdir;
#[cfg(unix)]
pub mod parent_pipe;
pub mod parent_watch;
mod provider_health;
pub mod run_timing;
mod storage;
pub mod store_smoke;
pub mod telemetry;
pub mod tool_path;
#[cfg(windows)]
pub mod win_env;
#[cfg(windows)]
pub mod win_short_path;
#[cfg(windows)]
pub mod win_std_handles;
mod workflow_forge;
mod workflow_issues;

pub use client::{Client, ClientError};
pub use daemon::{
    resolve_consent_executable, resolve_tamma_cli, start, tamma_mcp_spec, DaemonConfig,
    RunningDaemon, StartError, CONSENT_EXECUTABLE_ENV, TAMMA_CLI_ENV,
};
pub use ipc::{
    UserSessionKind, UserSessionSecret, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED,
};
/// The build this daemon came from: `TAMMA_BUILD_ID` at compile time (release builds set it to
/// the commit), `None` for local builds. Tamma Desktop compares it with its own so it never
/// keeps a service from another build of the same version.
pub const BUILD_ID: Option<&str> = option_env!("TAMMA_BUILD_ID");

/// Reads the local time zone for zone-less reset times; call before starting any thread.
pub use tamma_providers::limits::capture_local_offset;

/// If `argv[1]` selects one of Tamma's internal OS sandbox helpers (`tamma-sandbox-probe` or
/// `tamma-sandbox-exec`), runs it immediately and returns its exit code. Call as the very first
/// line of `main()` in both `tammad` and `tamma` before any runtime, state root, or logging starts.
pub fn maybe_run_sandbox_subcommand() -> Option<i32> {
    let first = std::env::args_os().nth(1)?;
    if first == tamma_sandbox::probe::MARKER {
        return Some(tamma_sandbox::probe::main());
    }
    if first == tamma_providers::sandbox::EXEC_MARKER {
        return Some(tamma_providers::sandbox::exec_main());
    }
    None
}

mod decisions;
mod juice_keychain;
mod mcp_servers;
mod secret_providers;
mod secrets;
pub use decisions::CODE_KEYCHAIN_UNAVAILABLE;
#[cfg(target_os = "macos")]
mod keychain_acl;
mod net_digests;
mod os_store;
mod provider_keychain;
mod saqr_key;
mod sign_in_keychain;

#[cfg(test)]
mod test_support;
