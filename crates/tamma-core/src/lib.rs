//! Core domain types shared by every TammaDesktop crate.
//!
//! * [`event`] — the immutable DCB event envelope (`AGGREGATE.ACTION.STATUS`) and tag index types.
//! * [`seq`] — the monotonic committed sequence number (decimal string on the wire).
//! * [`command`] — idempotent command identity (UUIDv7), principals, request digests and
//!   Dynamic Consistency Boundary selectors.
//! * [`protocol`] — IPC protocol version and capability negotiation (fail-closed on major drift).
//! * [`os_keychain`] — keeps test binaries out of the real OS keychain.
//! * [`paths`] — canonical `TAMMA_HOME` state-root resolution.
//! * [`roles`] — the 15 canonical roles, the Local / Lite / Full tiers and the older-name mapping.
//! * [`redact`] — secret scrubbing and byte budgets applied before any diagnostic is serialized.
//! * [`error`] — shared error type and stable JSON-RPC application error codes.
//! * [`loopback_requests`] — request heads from a loopback listener anything may connect to.
//! * [`spawn_retry`] — starts a program that may be busy being written (Linux `ETXTBSY`).
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod act_events;
pub mod act_own;
pub mod agent_pids;
pub mod check_definitions;
pub mod command;
pub mod descriptors;
pub mod disk_full;
pub mod error;
pub mod event;
pub mod first_start;
pub mod homes;
pub mod long_lived;
pub mod lookup_log;
pub mod loopback_requests;
pub mod origin;
pub mod os_keychain;
pub mod paths;
pub mod private_dir;
pub mod process;
pub mod protocol;
pub mod redact;
pub mod roles;
pub mod sandbox_write_roots;
pub mod seq;
pub mod spawn_retry;
pub mod tamma_ports;
pub mod tool_folders;
pub mod tool_path;
pub mod unattended;
pub mod version_check;
pub mod win_path;

pub use agent_pids::AGENT_SESSION_ENV;
pub use command::{CommandId, EventFilter, PrincipalId, RequestDigest};
pub use error::{CoreError, ErrorCode};
pub use event::{EventType, NewEvent, StoredEvent, Tag};
pub use paths::StateRoot;
pub use protocol::{
    Capabilities, Hello, HelloAck, ProtocolVersion, UserSessionAuth, PROTOCOL_VERSION,
};
pub use seq::Seq;

/// Hard ceiling for any single IPC frame body (kind byte + payload): 1 MiB.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Maximum number of matching events delivered as a live delta before a client is handed a
/// compact snapshot instead.
pub const REPLAY_WINDOW: usize = 128;

/// How deep runs nest: a root run has depth 0, and a child may be started only while
/// `child_depth <= MAX_WORKFLOW_DEPTH`. Tamma AI's child runs and a local start's walk of
/// `requires.flows` both use it.
pub const MAX_WORKFLOW_DEPTH: u8 = 3;

/// Upper bound for a single serialized event payload stored inline in SQLite. Anything larger
/// belongs in the content-addressed blob store and is referenced by digest.
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 256 * 1024;

/// The first whole Unix millisecond after now: every file written so far changed at or before
/// it, whatever part of a millisecond the file system keeps.
pub fn unix_ms_ceil() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .map_or(0, |ms| ms.saturating_add(1))
}

/// Current UTC time as an RFC 3339 string with millisecond precision.
pub fn now_rfc3339() -> String {
    format_timestamp(time::OffsetDateTime::now_utc())
}

fn format_timestamp(now: time::OffsetDateTime) -> String {
    let now = now
        .replace_nanosecond(now.millisecond() as u32 * 1_000_000)
        .unwrap_or(now);
    now.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| now.unix_timestamp().to_string())
}

pub mod experimental;

#[cfg(test)]
#[path = "../tests/unit/event_time.rs"]
mod event_time;
