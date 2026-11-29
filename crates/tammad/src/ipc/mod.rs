//! Local IPC: framing, JSON-RPC messages, transports and the per-connection router.

pub mod codec;
mod connectors;
mod providers;
pub mod router;
pub mod rpc;
mod terminal;
mod threads;
pub mod transport;
mod workflows;
mod workspace;

pub(crate) use connectors::{document_source as connector_document_source, WorkflowGovernance};
pub(crate) use providers::event_sink as provider_event_sink;
pub(crate) use terminal::event_sink as terminal_event_sink;
pub(crate) use threads::{kicker as thread_kicker, ThreadGovernance};
pub(crate) use workspace::record as record_event;
