//! Local IPC: framing, JSON-RPC messages, transports and the per-connection router.

mod activity;
pub(crate) mod blocks_v1;
mod brain;
mod cli_install;
pub mod codec;
mod connectors;
pub(crate) mod context;
mod environments;
pub(crate) mod gateway;
pub mod governance;
mod health;
mod lawh;
pub mod lawh_hosted;
#[cfg(target_os = "macos")]
pub(crate) mod macos_peer;
mod mcp;
mod native;
pub(crate) mod providers;
mod remote_reads;
pub mod router;
pub mod rpc;
mod run_timing;
mod saqr;
mod secret_hooks;
mod secrets;
mod storage;
mod terminal;
mod threads;
pub mod transport;
pub(crate) mod usage;
#[cfg(windows)]
pub(crate) mod win_peer;
mod workflows;
mod workspace;

pub(crate) use connectors::{document_source as connector_document_source, WorkflowGovernance};
#[doc(hidden)]
pub use gateway::delay_relay_routing_for_tests;
pub use governance::{
    UserSessionKind, UserSessionSecret, CODE_AGENT_FORBIDDEN, CODE_USER_SESSION_REQUIRED,
};
pub(crate) use lawh::{drain_gates as lawh_drain_gates, store_sink as lawh_store_sink};
pub(crate) use native::{
    reconcile_at_start as native_reconcile_at_start, store_sink as native_store_sink,
};
pub use native::{ConsentProof, ATTESTATION_FILE, ATTESTATION_PARAM};
pub(crate) use providers::event_sink as provider_event_sink;
pub(crate) use providers::store_append as provider_store_append;
pub use saqr::SaqrHost;
pub(crate) use saqr::{kept_start_allowed, DeviceCheck, RemoteAccess, SaqrPeerTransport};
pub(crate) use secret_hooks::sync_projects as secret_hooks_open_projects;
pub use secret_hooks::SecretHooks;
pub(crate) use terminal::event_sink as terminal_event_sink;
pub(crate) use threads::{kicker as thread_kicker, ThreadGovernance};
pub(crate) use workspace::record as record_event;

#[cfg(test)]
#[path = "tests/store_delivery.rs"]
mod store_delivery;

#[cfg(test)]
#[path = "tests/service_shutdown.rs"]
mod service_shutdown;
