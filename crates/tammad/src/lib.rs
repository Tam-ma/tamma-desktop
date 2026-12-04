//! `tammad` — the headless TammaDesktop daemon.
//!
//! * [`lock`] — single-instance advisory lock + `daemon.pid` attach metadata.
//! * [`ipc`] — 1 MiB-bounded length-prefixed framing, JSON-RPC 2.0 routing, Unix socket /
//!   Windows Named Pipe transports.
//! * [`daemon`] — bootstrap, accept loop and graceful drain.
//! * [`client`] — async protocol client.
//! * [`logging`] — redacted, budgeted structured JSON logs.
//! * [`parent_watch`] — a Desktop-launched daemon stops when its app is gone.

#![deny(unsafe_code)]

mod brain_devruns;
mod brain_exec;
mod brain_requirements;
pub mod client;
pub mod daemon;
mod github_host;
mod handoff_host;
pub mod ipc;
pub mod lock;
pub mod logging;
#[cfg(unix)]
pub mod parent_pipe;
pub mod parent_watch;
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

mod decisions;
pub use decisions::CODE_KEYCHAIN_UNAVAILABLE;
#[cfg(target_os = "macos")]
mod keychain_acl;
mod net_digests;
mod os_store;
mod provider_keychain;
mod sign_in_keychain;
