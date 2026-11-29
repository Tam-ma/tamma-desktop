#![deny(unsafe_code)]
//! The zero-PTY contract (MOBILE-REMOTE §1): the companion never exposes a raw terminal. Any
//! `pty.*` / `terminal.*` / `shell.*` / `tty.*` method is refused with `REMOTE.PTY_FORBIDDEN`
//! before anything is encrypted or queued; everything else must be on the explicit allowlist.

use tamma_saqr::allowlist::{self, Delivery, REMOTE_METHODS};

use crate::error::FfiResult;

/// How an allowed method may be delivered.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaqrCommandDelivery {
    /// Live connectivity only (verdicts, stop, reads).
    LiveOnly,
    /// May be queued offline and held by the relay as a sealed envelope.
    Holdable,
}

impl From<Delivery> for SaqrCommandDelivery {
    fn from(d: Delivery) -> Self {
        match d {
            Delivery::LiveOnly => SaqrCommandDelivery::LiveOnly,
            Delivery::Holdable => SaqrCommandDelivery::Holdable,
        }
    }
}

/// One allowlisted remote method.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrRemoteMethod {
    pub method: String,
    pub delivery: SaqrCommandDelivery,
}

/// `true` for terminal-shaped methods.
#[uniffi::export]
pub fn is_pty_method(method: String) -> bool {
    allowlist::is_pty_method(&method)
}

/// Refuses PTY methods (`REMOTE.PTY_FORBIDDEN`) and anything off the allowlist
/// (`REMOTE.METHOD_FORBIDDEN`); returns the delivery class otherwise.
#[uniffi::export]
pub fn assert_mobile_command_allowed(method: String) -> FfiResult<SaqrCommandDelivery> {
    Ok(allowlist::check_live(&method)?.into())
}

/// As [`assert_mobile_command_allowed`], and additionally refuses live-only methods for the
/// offline queue (`REMOTE.LIVE_REQUIRED`).
#[uniffi::export]
pub fn assert_offline_command_allowed(method: String) -> FfiResult<()> {
    Ok(allowlist::check_offline(&method)?)
}

/// The full remote allowlist (contains no terminal method by construction).
#[uniffi::export]
pub fn remote_method_allowlist() -> Vec<SaqrRemoteMethod> {
    REMOTE_METHODS
        .iter()
        .map(|(m, d)| SaqrRemoteMethod {
            method: (*m).to_owned(),
            delivery: (*d).into(),
        })
        .collect()
}
