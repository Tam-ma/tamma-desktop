//! `tamma-connectors` — multi-account forge and tracker connectors for `tammad` (Epic D8).
//!
//! * **Accounts (D8-1):** several accounts per host, staged credential rotation in a secret
//!   vault (only opaque references reach SQLite), effective binding resolution and negotiated
//!   capabilities.
//! * **Branch stacks (D8-2):** stacks from local (possibly unpublished) parents over
//!   `tamma-git`, drift detection, CAS restacks and a resumable root-first stack merge.
//! * **Forges (D8-3):** one [`forge::ForgeConnector`] contract with GitHub, GitLab and Gitea
//!   adapters: pull requests, anchored reviews, guarded merges, CI normalization, bounded log
//!   tailing and selective job reruns.
//! * **Linear (D8-4):** a resumable GraphQL sync into an offline cache with typed hierarchy
//!   edges, cached navigation, and bidirectional-aware document publication.
//! * **GitHub Projects v2 / Jira (D8-5):** field and sprint discovery, typed field updates and
//!   validated transitions.
//!
//! Every effect runs through one governed, idempotent mutation protocol and every committed
//! change is recorded in a transactional outbox drained to the DCB event store. Providers are
//! reached through the [`http::HttpTransport`] port; tests use deterministic fakes from
//! the test-fixtures feature.
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod cache;
pub mod db;
pub mod error;
pub mod events;
pub mod forge;
pub mod github_projects;
pub mod http;
pub mod ids;
pub mod jira;
pub mod juice;
pub mod linear;
pub mod mcp_remote;
pub mod publish;
mod service;
pub mod stack;
#[cfg(feature = "test-fixtures")]
pub mod testing;
pub mod vault;

pub use error::{ConnectorError, Result};
pub use events::{null_sink, store_sink, ConnectorEvent, EventSink};
pub use service::{
    CachedPrLink, ConfirmAll, ConfirmedProjectRepo, Connectors, ConnectorsConfig, Decision,
    DocumentSource, Faults, Governance, FAULT_POINTS, METHODS,
};

#[cfg(test)]
#[path = "../tests/unit/test_locks.rs"]
mod test_locks;
#[cfg(test)]
use test_locks::poison_test_lock;
