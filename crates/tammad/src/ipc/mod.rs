//! Local IPC: framing, JSON-RPC messages, transports and the per-connection router.

pub mod codec;
pub mod router;
pub mod rpc;
mod terminal;
pub mod transport;
mod workspace;

pub(crate) use terminal::event_sink as terminal_event_sink;
pub(crate) use workspace::record as record_event;
