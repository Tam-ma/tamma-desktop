//! # tamma-saqr-ffi — the native companion bridge over [`tamma_saqr`]
//!
//! One UniFFI component consumed by the Swift (`apps/ios`) and Kotlin companions. Bindings are
//! generated reproducibly from the compiled library with the bundled `uniffi-bindgen` binary:
//!
//! ```text
//! cargo build -p tamma-saqr-ffi
//! cargo run -p tamma-saqr-ffi --bin uniffi-bindgen -- generate \
//!     --library target/debug/libtamma_saqr_ffi.dylib --language swift --out-dir apps/ios/Bindings
//! cargo run -p tamma-saqr-ffi --bin uniffi-bindgen -- generate --no-format \
//!     --library target/debug/libtamma_saqr_ffi.dylib --language kotlin \
//!     --out-dir apps/android/core/domain/src/main/kotlin
//! ```
//!
//! (`SAQR_UPDATE_BINDINGS=1 cargo test -p tamma-saqr-ffi --test bindings` does both.)
//!
//! | Module | Surface |
//! |---|---|
//! | [`pairing`] | `parse_pairing_qr`, `derive_sas`, [`SaqrPairingSession`] |
//! | [`session`] | [`SaqrNoiseSession`] — Noise IK handshake, DPoP-bound commands, record framing |
//! | [`envelope`], [`dpop`] | `seal_envelope` / `open_envelope`, relay envelope v1, `build_dpop_proof` |
//! | [`queue`], [`sync`] | the six-state [`SaqrOfflineQueue`], the `after_seq` delta reconciler |
//! | [`push`], [`guard`] | the content-free `{ wakeCode }` validator, the zero-PTY command guard |
//!
//! Only the UniFFI macro expansion contains `unsafe` (its `extern "C"` shims); every module
//! here is `#![deny(unsafe_code)]`. Secrets cross the boundary only as caller-owned byte
//! buffers, are zeroized after conversion and never appear in `Debug`, errors or logs.
#![cfg_attr(test, allow(clippy::disallowed_types))]

uniffi::setup_scaffolding!();

pub mod dpop;
pub mod envelope;
mod error;
pub mod guard;
pub mod keys;
pub mod pairing;
pub mod push;
pub mod queue;
pub mod session;
pub mod sync;
mod util;

pub use dpop::{build_dpop_proof, dpop_ath, dpop_jwk_thumbprint, saqr_htu, SaqrDpopClaims};
pub use envelope::{
    decode_relay_envelope, encode_relay_envelope, open_envelope, seal_envelope, SaqrFrameHeader,
    SaqrFrameType, SaqrOpenedEnvelope, SaqrPurpose, SaqrRelayEnvelope,
};
pub use error::SaqrFfiError;
pub use guard::{
    assert_mobile_command_allowed, assert_offline_command_allowed, is_pty_method,
    remote_method_allowlist, SaqrCommandDelivery, SaqrRemoteMethod,
};
pub use keys::{SaqrDeviceKeys, SaqrSecretMaterial};
pub use pairing::{
    derive_sas, encode_pairing_qr, normalize_sas, parse_pairing_qr, sas_canonical, sas_matches,
    SaqrHostKeyBundle, SaqrPairingInvite, SaqrPairingSession, SaqrRouteHint, SaqrRouteKind,
    SaqrSasTranscript,
};
pub use push::{validate_wake_payload, SaqrWakePayload, WAKE_PAYLOAD_MAX_BYTES};
pub use queue::{
    queue_can_transition, queue_state_copy, queue_state_label, SaqrOfflineQueue, SaqrQueueFailure,
    SaqrQueueFailureCode, SaqrQueueItem, SaqrQueueState, SaqrQueueTransition, SaqrSupersede,
};
pub use session::{SaqrNoiseSession, SaqrSessionGrant};
pub use sync::{
    accept_decision_revision, plan_sync_resume, reconcile_sync_deltas, SaqrReconcileOutcome,
    SaqrResumeKind, SaqrResumePlan, SaqrSyncCursor, SaqrSyncDelta,
};

/// Saqr wire protocol version spoken by this bridge.
#[uniffi::export]
pub fn saqr_protocol_version() -> u8 {
    tamma_saqr::PROTOCOL_VERSION
}
