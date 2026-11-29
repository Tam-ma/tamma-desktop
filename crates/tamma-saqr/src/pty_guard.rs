//! D7-6 PTY lease scope guard (MOBILE-REMOTE §6, owner decision).
//!
//! The daemon's single-writer PTY lease (terminal id/epoch, principal, session generation,
//! expiry, fencing token, ring buffer) is exclusively for **Desktop ↔ local `tamma-cli`**
//! handoff and provider agents. A remote mobile principal can never acquire, hold, take over or
//! write through a lease: [`authorize_pty`] refuses it with `REMOTE.PTY_FORBIDDEN`.

use crate::error::{codes, Result, SaqrError};

/// Who is asking for terminal access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// The desktop app over local IPC.
    LocalDesktop,
    /// `tamma-cli` over local IPC.
    LocalCli,
    /// Another local IPC client (e.g. a provider agent runner).
    LocalOther(String),
    /// A paired remote device (any transport).
    RemoteDevice { device_id: String },
}

/// The prefix remote principals carry when they reach the daemon's command path.
pub const REMOTE_PRINCIPAL_PREFIX: &str = "device:";

impl Principal {
    /// Classifies a daemon principal name.
    pub fn from_name(name: &str) -> Principal {
        if let Some(id) = name.strip_prefix(REMOTE_PRINCIPAL_PREFIX) {
            return Principal::RemoteDevice {
                device_id: id.to_owned(),
            };
        }
        match name {
            "desktop" | "tamma-desktop" => Principal::LocalDesktop,
            "cli" | "tamma" | "tamma-cli" => Principal::LocalCli,
            other => Principal::LocalOther(other.to_owned()),
        }
    }

    /// The daemon principal name for a remote device.
    pub fn remote_name(device_id: &str) -> String {
        format!("{REMOTE_PRINCIPAL_PREFIX}{device_id}")
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Principal::RemoteDevice { .. })
    }
}

/// Terminal operations subject to the guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PtyOp {
    Attach,
    AcquireLease,
    Takeover,
    Write,
}

/// Allows local principals (D2 single-writer handoff stays in `tamma-pty`); refuses remote ones.
pub fn authorize_pty(principal: &Principal, _op: PtyOp) -> Result<()> {
    if principal.is_remote() {
        return Err(SaqrError::forbidden(
            codes::PTY_FORBIDDEN,
            "remote devices cannot attach to or write a terminal; the PTY lease is local-only",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_principals_never_get_a_lease_and_locals_keep_theirs() {
        let remote = Principal::from_name(&Principal::remote_name("device_01"));
        for op in [
            PtyOp::Attach,
            PtyOp::AcquireLease,
            PtyOp::Takeover,
            PtyOp::Write,
        ] {
            assert_eq!(
                authorize_pty(&remote, op).map_err(|e| e.code),
                Err(codes::PTY_FORBIDDEN)
            );
            assert_eq!(authorize_pty(&Principal::LocalDesktop, op), Ok(()));
            assert_eq!(
                authorize_pty(&Principal::from_name("tamma-cli"), op),
                Ok(())
            );
        }
    }
}
