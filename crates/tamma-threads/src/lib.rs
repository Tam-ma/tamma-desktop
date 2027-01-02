//! `tamma-threads`: the durable thread tree, local delegation and the layered catalog.
//!
//! * **D9-1** ([`tree`]): parent / child threads in `TAMMA_HOME/threads/threads.sqlite`,
//!   generation-fenced attempts, durable child notices that wake the parent across restarts,
//!   steer / queue / restart message modes (steers mirror silently into the parent), fork and
//!   merge-back of typed outputs, and subtree cancellation that preserves dirty checkouts.
//! * **D9-2** ([`delegation`]): local-only (ADR-D7) worktree children and multi-model-family
//!   review panels across D3 provider accounts, with admission, failover and handoff.
//! * **D9-3** ([`config`], [`catalog`]): builtin → global → repo → local/runtime config with
//!   field-level provenance, pinned workflow versions and live governance floors.
//! * **D1-3** ([`import`]): the signed `tamma-local-export-v1` importer.
//!
//! Every mutation commits with its DCB events through a transactional outbox that drains to
//! `tamma-store` ([`events::store_sink`]).
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod catalog;
pub mod config;
pub mod db;
pub mod delegation;
pub mod error;
pub mod events;
pub mod failure;
pub mod import;
mod messaging;
pub mod project_repos;
mod projects;
mod prompts;
pub mod providers;
pub mod service;
pub mod tree;

pub use error::{Result, ThreadsError, NESTED};
pub use events::{null_sink, store_sink, EventSink, ThreadEvent};
pub use failure::FailureCode;
pub use import::TrustedKey;
pub use messaging::AgentIdentity;
pub use messaging::{AgentCheckout, AgentSessionInfo};
pub use projects::WorktreeThreadLink;
pub use providers::{
    CancelCheck, HubProviders, NoProviders, ProviderPort, TurnRequest, TurnResult,
};
pub use service::{
    CatalogGovernance, Faults, Governance, Kicker, Threads, ThreadsConfig, FAULT_POINTS, METHODS,
};
