//! `tamma-computer-use` — the standalone native runtime brokers of Epic D11.
//!
//! The crate has no dependency on `tammad` internals. The daemon hosts a [`NativeRuntime`],
//! hands it an [`AuditSink`] that appends to the DCB event store, and forwards the
//! `browser.*`, `device.session.*`, `computer_use.*` and `xcode.*` JSON-RPC methods to
//! [`NativeRuntime::dispatch`].
//!
//! * [`browser`] — D11-1: validated persistent / ephemeral browser profiles, the isolated
//!   Reading Room, the `preview_*` session broker with generation-bound `aria-ref` snapshot
//!   refs, and the explicit single-tab external CDP / extension / WebDriver attachment grant.
//! * [`device`] — D11-2: pinned `(host_id, device_id, device_generation)` iOS / Android device
//!   sessions with a bounded latest-frame queue, geometry-bound input, a single controller
//!   lease and human handoff, over CoreSimulator, remote-Mac SSH and adb backends.
//! * [`computer`] — D11-3: governed native OS computer-use with semantic `ax-ref` targeting,
//!   hard fail-closed exclusions, expiring per-window safety leases, human mouse auto-pause,
//!   the global kill switch, the replay-never-injects guard and crash reconciliation.
//! * [`xcode`] — D11-4: typed `xcodebuild` / `simctl` / SwiftPM planning, a diagnostics parser,
//!   governed Xcode MCP discovery and unconditional human escalation for signing changes and
//!   credential dialogs.
//!
//! Every effect is preceded by an admission audit event: if the sink cannot record it the
//! effect is refused. Revocations always apply first and queue their audit in a bounded
//! outbox when the sink is unavailable.
#![cfg_attr(test, allow(clippy::disallowed_types))]
#![forbid(unsafe_code)]

pub mod audit;
pub mod browser;
pub mod clock;
pub mod computer;
pub mod device;
pub mod error;
pub mod exec;
pub mod redact;
pub mod runtime;
pub mod xcode;

pub use audit::{memory_sink, AuditEvent, AuditOutbox, AuditSink};
pub use clock::{Clock, ManualClock, MonotonicClock};
pub use error::{codes, CuError, ErrorKind, Result};
pub use runtime::{
    handles, Backends, CallContext, LeaseCounts, NativeRuntime, RuntimeConfig, RuntimeMode,
    SweepReport,
};

/// Event types written by the native runtime (all three-segment DCB types).
pub const EVENT_TYPES: &[&str] = &[
    "BROWSER.PROFILE.OPENED",
    "BROWSER.PROFILE.CLOSED",
    "BROWSER.PROFILE.DELETED",
    "BROWSER.SESSION.OPENED",
    "BROWSER.SESSION.CLOSED",
    "BROWSER.ACTION.ADMITTED",
    "BROWSER.ACTION.COMPLETED",
    "BROWSER.ACTION.FAILED",
    "BROWSER.GRANT.ISSUED",
    "BROWSER.GRANT.REVOKED",
    "BROWSER.RECORDING.STARTED",
    "BROWSER.RECORDING.STOPPED",
    "DEVICE_SESSION.SESSION.OPENED",
    "DEVICE_SESSION.SESSION.CLOSED",
    "DEVICE_SESSION.SESSION.INVALIDATED",
    "DEVICE_SESSION.ACTION.ADMITTED",
    "DEVICE_SESSION.ACTION.COMPLETED",
    "DEVICE_SESSION.ACTION.FAILED",
    "DEVICE_SESSION.HANDOFF.PAUSED",
    "DEVICE_SESSION.HANDOFF.COMPLETED",
    "DEVICE_SESSION.CONTROL.RESUMED",
    "COMPUTER_USE.LEASE.GRANTED",
    "COMPUTER_USE.LEASE.DENIED",
    "COMPUTER_USE.LEASE.PAUSED",
    "COMPUTER_USE.LEASE.RESUMED",
    "COMPUTER_USE.LEASE.REVOKED",
    "COMPUTER_USE.LEASE.EXPIRED",
    "COMPUTER_USE.ACTION.ADMITTED",
    "COMPUTER_USE.ACTION.COMPLETED",
    "COMPUTER_USE.ACTION.FAILED",
    "COMPUTER_USE.ACTION.DENIED",
    "COMPUTER_USE.KILL_SWITCH.ACTIVATED",
    "COMPUTER_USE.EFFECT.UNCERTAIN",
    "COMPUTER_USE.EFFECT.RECONCILED",
    "XCODE.COMMAND.ADMITTED",
    "XCODE.COMMAND.COMPLETED",
    "XCODE.COMMAND.FAILED",
    "XCODE.SIGNING.ESCALATED",
    "XCODE.CREDENTIAL.ESCALATED",
];
