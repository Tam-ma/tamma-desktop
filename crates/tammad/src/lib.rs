//! `tammad` — the headless TammaDesktop daemon.
//!
//! * [`lock`] — single-instance advisory lock + `daemon.pid` attach metadata.
//! * [`ipc`] — 1 MiB-bounded length-prefixed framing, JSON-RPC 2.0 routing, Unix socket /
//!   Windows Named Pipe transports.
//! * [`daemon`] — bootstrap, accept loop and graceful drain.
//! * [`client`] — async protocol client.
//! * [`logging`] — redacted, budgeted structured JSON logs.

pub mod client;
pub mod daemon;
pub mod ipc;
pub mod lock;
pub mod logging;
pub mod telemetry;

pub use client::{Client, ClientError};
pub use daemon::{
    resolve_consent_executable, start, DaemonConfig, RunningDaemon, StartError,
    CONSENT_EXECUTABLE_ENV,
};
