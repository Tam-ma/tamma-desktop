//! `tamma-store` — the daemon's single-writer SQLite WAL Dynamic Consistency Boundary event
//! store.
//!
//! * Immutable `dcb_events` + `dcb_event_tags` with a monotonic `seq` (never reused).
//! * Materialized CQRS projections updated in the **same** transaction as the events and the
//!   idempotent `command_receipts` row ([`append`], [`projection`]).
//! * Keyset paging capped at 128 events, delta-or-snapshot cursor sync and deterministic
//!   historical replay ([`query`], [`Store::state_at`]).
//! * A content-addressed blob store with size caps and LRU eviction of expendable artifacts
//!   ([`blob`]).
//! * Crypto-shredding: project and user events are sealed under per-scope data keys, and
//!   erasing a scope deletes its key while the log stays append-only ([`shred`]).
//! * Resource telemetry, explicit WAL checkpoints and append-throughput counters for the
//!   daemon's self-healing engine ([`telemetry`]).
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod append;
pub mod blob;
pub mod error;
pub mod migrations;
pub mod projection;
pub mod query;
pub mod shred;
mod store;
pub mod telemetry;

pub use append::{AppendOutcome, AppendRequest, CommandIdentity, Receipt, ReceiptOutcome};
pub use blob::{BlobLookup, BlobRef, Retention};
pub use error::{Result, StoreError};
pub use query::{EventPage, EventQuery, Snapshot, SnapshotReason, SyncResponse};
pub use shred::{ShredReport, ShredScope};
pub use store::{
    BackupManifest, BootstrapRow, BootstrapSnapshot, PragmaReport, ReconcileReport, ReplaySession,
    Store, StoreConfig, StoreDiagnostics, Synchronous,
};
pub use telemetry::{
    AppendStats, CheckpointMode, CheckpointReport, EventFamily, EventGrowth, EventStats,
    StoreTelemetry,
};
