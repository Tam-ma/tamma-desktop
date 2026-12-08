//! `tamma-lawh`: the standalone Tamma Lawh Reading Room & Decision Server core (Epic D10).
//!
//! A **workspace is the tenant boundary**: every operation runs in exactly one tenant, every
//! row is tenant-scoped with composite parents, and unknown and unauthorized resources share
//! one 404 shape. The crate has no dependency on `tammad`; the daemon wires it to IPC, the
//! event store and the D4 workflow runtime through [`EventSink`] and [`GateResumer`].
//!
//! | Story | Modules |
//! |---|---|
//! | D10-1 tenancy, keys, storage, publish, search | [`service`], [`authz`], [`crypto`], [`blobs`], [`paths`], [`scanner`], [`publish`], [`search`] |
//! | D10-3 decisions, agreement, comments | [`decisions`], [`comments`] |
//! | D10-4 typed publishers, gate bindings | [`publishers`], [`gates`] |
//! | D10-5 agent pairing, live hints, cursors, external Lawh | [`agents`], [`live`], [`cursor`], [`external`] |
//! | Hosted mirror (opt-in, minimisation, offline queue, scanner-first send, exactly-once inbound) | [`hosted`], [`minimize`] |
//! | D10-6 isolation / event contract suites | `tests/` |
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod agents;
pub mod authz;
pub mod blobs;
pub mod comments;
pub mod crypto;
pub mod cursor;
pub mod db;
pub mod decisions;
pub mod error;
pub mod events;
pub mod external;
pub mod gates;
pub mod hosted;
pub mod ids;
pub mod live;
pub mod minimize;
pub mod paths;
pub mod publish;
pub mod publishers;
pub mod scanner;
pub mod search;
pub mod service;

pub use authz::{Actor, Ctx, Role, Tenant};
pub use error::{ErrorKind, LawhError, Result};
pub use events::{null_sink, EventSink, LawhEvent, EVENT_TYPES};
pub use gates::{GateResume, GateResumer};
pub use hosted::{ApplyReport, HostedLink, HostedOp, SendOutcome};
pub use minimize::Minimizer;
pub use service::{system_clock, Clock, Faults, Lawh, LawhConfig, FAULT_POINTS, METHODS};
