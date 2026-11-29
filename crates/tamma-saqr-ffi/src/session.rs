#![deny(unsafe_code)]
//! [`SaqrNoiseSession`]: `Noise_IK_25519_ChaChaPoly_SHA256` session open with a DPoP proof and
//! an optional `after_seq` resume cursor, then DPoP-bound commands framed as bounded Noise
//! records (`u16be ‖ record`), authenticated replies, sealed offline commands and receipts.
//!
//! Every command passes the zero-PTY guard *before* anything is encrypted.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tamma_saqr::allowlist;
use tamma_saqr::client::{open_session, PendingSession, SessionClient};

use crate::error::{codes, FfiResult, SaqrFfiError};
use crate::keys::SaqrDeviceKeys;
use crate::sync::SaqrSyncCursor;
use crate::util::{parse_json, public32};

/// The decrypted session grant (minus the envelope secret, which stays inside Rust).
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrSessionGrant {
    pub session_id: String,
    pub generation: u64,
    pub envelope_epoch: u32,
    /// The host's resume plan (`{"kind":"delta"|"snapshot",…}`) when a cursor was offered.
    pub resume_plan_json: Option<String>,
}

enum State {
    Pending(Box<PendingSession>),
    Open(Box<SessionClient>),
    Closed,
}

/// One device ↔ host session.
#[derive(uniffi::Object)]
pub struct SaqrNoiseSession {
    host_id: String,
    handshake: Vec<u8>,
    state: Mutex<State>,
}

impl std::fmt::Debug for SaqrNoiseSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaqrNoiseSession")
            .field("host_id", &self.host_id)
            .field("open", &self.is_open())
            .finish_non_exhaustive()
    }
}

fn state_error(message: &str) -> SaqrFfiError {
    SaqrFfiError::new(codes::SESSION_STATE, message)
}

#[uniffi::export]
impl SaqrNoiseSession {
    /// Builds Noise IK message 1 (`session.open` + DPoP proof, plus `storeId`/`afterSeq` when
    /// resuming). Send [`Self::handshake_message`], then pass the host's reply to
    /// [`Self::finish`].
    #[uniffi::constructor]
    pub fn open(
        device: Arc<SaqrDeviceKeys>,
        host_id: String,
        host_noise_public: Vec<u8>,
        now_ms: u64,
        resume: Option<SaqrSyncCursor>,
    ) -> FfiResult<Arc<Self>> {
        let host_noise = public32(&host_noise_public, "Noise public keys are 32 bytes")?;
        let (m1, pending) = open_session(
            &device.inner,
            &host_id,
            host_noise,
            now_ms,
            resume.as_ref().map(|c| (c.store_id.as_str(), c.seq)),
        )?;
        Ok(Arc::new(SaqrNoiseSession {
            host_id,
            handshake: m1,
            state: Mutex::new(State::Pending(Box::new(pending))),
        }))
    }

    pub fn handshake_message(&self) -> Vec<u8> {
        self.handshake.clone()
    }

    /// Completes the handshake (Noise IK message 2) and reads the session grant.
    pub fn finish(&self, message: Vec<u8>) -> FfiResult<SaqrSessionGrant> {
        let mut guard = self.lock();
        let State::Pending(pending) = std::mem::replace(&mut *guard, State::Closed) else {
            return Err(state_error("the handshake already finished"));
        };
        let client = pending.finish(&message)?;
        let grant = SaqrSessionGrant {
            session_id: client.session_id.clone(),
            generation: client.generation,
            envelope_epoch: client.envelope_epoch,
            resume_plan_json: client.resume_plan().map(|v| v.to_string()),
        };
        *guard = State::Open(Box::new(client));
        Ok(grant)
    }

    pub fn is_open(&self) -> bool {
        matches!(&*self.lock(), State::Open(_))
    }

    /// Encrypts a DPoP-bound live command into `u16be ‖ record` wire bytes. PTY and
    /// non-allowlisted methods are refused before encryption.
    pub fn command(
        &self,
        method: String,
        params_json: String,
        command_id: String,
        now_ms: u64,
    ) -> FfiResult<Vec<u8>> {
        allowlist::check_live(&method)?;
        let params = parse_json(&params_json)?;
        self.with_open(|c| Ok(c.command(&method, params, &command_id, now_ms)?))
    }

    /// Authenticates, reassembles and decodes a reply (JSON text).
    pub fn read_reply(&self, wire: Vec<u8>, now_ms: u64) -> FfiResult<String> {
        self.with_open(|c| Ok(c.read_reply(&wire, now_ms)?.to_string()))
    }

    /// Seals a holdable command (phone-to-host) for relay holding; live-only and PTY methods
    /// are refused.
    pub fn seal_offline(
        &self,
        method: String,
        params_json: String,
        command_id: String,
        now_ms: u64,
        ttl_ms: u64,
    ) -> FfiResult<Vec<u8>> {
        allowlist::check_offline(&method)?;
        let params = parse_json(&params_json)?;
        self.with_open(|c| Ok(c.seal_offline(&method, params, &command_id, now_ms, ttl_ms)?))
    }

    /// Opens a host-to-phone sealed receipt for this device (JSON text).
    pub fn open_receipt(&self, frame: Vec<u8>, now_ms: u64) -> FfiResult<String> {
        self.with_open(|c| Ok(c.open_receipt(&frame, now_ms)?.to_string()))
    }

    /// Drops all session keys; later calls fail with `SESSION.STATE`.
    pub fn close(&self) {
        *self.lock() = State::Closed;
    }
}

impl SaqrNoiseSession {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with_open<T>(&self, f: impl FnOnce(&mut SessionClient) -> FfiResult<T>) -> FfiResult<T> {
        match &mut *self.lock() {
            State::Open(client) => f(client),
            State::Pending(_) => Err(state_error("the handshake has not finished")),
            State::Closed => Err(state_error("the session is closed")),
        }
    }
}
