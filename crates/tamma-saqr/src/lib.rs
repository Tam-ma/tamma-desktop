//! # Tamma Saqr — zero-knowledge remote pairing, transport and recovery (Epic D7)
//!
//! A standalone library with **no dependency on the daemon**. The host (`tammad`) wires it in
//! through three seams: an [`EventSink`] (transactional outbox → DCB store), a
//! [`CommandExecutor`] (authorized remote commands → the same canonical commands and receipts as
//! local IPC) and plain JSON calls ([`Saqr::call`]).
//!
//! | Module | Story | Owns |
//! |---|---|---|
//! | [`qr`], [`sas`], [`dpop`], [`keys`] | D7-1 | pairing invitations, the 4-char SAS, RFC 9449 proofs, host/device keys |
//! | [`noise`], [`record`] | D7-2 | `Noise_IK_25519_ChaChaPoly_SHA256`, bounded record framing and reassembly |
//! | [`envelope`], [`sealed`] | D7-2 / D7-3 | relay envelope v1 (byte-compatible with `@tamma/saqr-protocol`) and XChaCha20-Poly1305 offline envelopes |
//! | [`routes`], [`allowlist`] | D7-2 | LAN → Tailscale → Cloudflare Tunnel → relay selection, `after_seq` resume, the remote command allowlist |
//! | [`pty_guard`], [`backup`] | D7-6 | remote principals never hold a PTY lease; Argon2id + XChaCha20-Poly1305 recovery |
//! | [`Saqr`] | all | `saqr.sqlite`: invitations, approval queue, device registry, receipts, outbox |
//!
//! Secret hygiene: private keys and envelope secrets exist in memory and, at rest, only wrapped
//! under a local root key kept in the OS keychain ([`root_key`]). Key types redact their
//! `Debug` output and no log line, event payload or error message carries key material.
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod allowlist;
pub mod backup;
pub mod client;
pub mod dpop;
pub mod envelope;
mod error;
pub mod keys;
pub mod noise;
pub mod pty_guard;
pub mod qr;
pub mod record;
pub mod root_key;
pub mod routes;
pub mod sas;
pub mod sealed;
mod service;
mod store;
pub mod util;

pub use error::{codes, ErrorKind, Result, SaqrError};
pub use root_key::{MemoryRootKeyStore, RootKeyStore};
pub use service::{
    account_subject, null_sink, Clock, CommandExecutor, EventSink, LocalDevice, Origin,
    OutboundDesktopPeer, PeerRelayTarget, RemoteCommand, Saqr, SaqrConfig, SaqrEvent,
    SessionsClosed, SessionsClosedHook, VerifiedPeerDevice, EVENT_TYPES,
};

/// Saqr wire protocol version (QR `v`, relay envelope `v`, Noise prologue).
pub const PROTOCOL_VERSION: u8 = 1;
