//! `tammad` — the headless TammaDesktop daemon.
//!
//! * [`lock`] — single-instance advisory lock + `daemon.pid` attach metadata.
//! * [`ipc`] — 1 MiB-bounded length-prefixed framing, JSON-RPC 2.0 routing, Unix socket /
//!   Windows Named Pipe transports.
//! * [`daemon`] — bootstrap, accept loop and graceful drain.
//! * [`client`] — async protocol client.
//! * [`logging`] — redacted, budgeted structured JSON logs.

#![deny(unsafe_code)]

mod brain_exec;
mod brain_requirements;
pub mod client;
pub mod daemon;
mod github_host;
mod handoff_host;
pub mod ipc;
pub mod lock;
pub mod logging;
pub mod telemetry;
pub mod tool_path;
#[cfg(windows)]
pub mod win_short_path;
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
/// Reads the local time zone for zone-less reset times; call before starting any thread.
pub use tamma_providers::limits::capture_local_offset;

mod decisions;
pub use decisions::CODE_KEYCHAIN_UNAVAILABLE;
mod provider_keychain;
