//! Where the Saqr root key lives: the OS keychain, through a [`RootKeyStore`] the host supplies.
//!
//! The root key wraps the host identity and every per-device envelope secret in
//! `saqr.sqlite`. Older builds kept it in a `saqr.key` file next to the database; on first open
//! that file is copied into the store, read back, and deleted. There is no file fallback: when
//! the store can't be read (a locked or headless keychain), [`crate::Saqr::open`] fails and remote
//! access stays off until it can.

use std::sync::Mutex;

use zeroize::Zeroizing;

use crate::error::{Result, SaqrError};

/// A single-slot secret store for the 32-byte Saqr root key.
pub trait RootKeyStore: Send + Sync {
    /// The stored key, or `None` when none has been saved yet. An error means the store can't
    /// be read right now; the caller must not create a new key then.
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>>;
    /// Saves `key`, replacing any earlier value.
    fn save(&self, key: &[u8]) -> Result<()>;
}

/// An in-memory store for tests of this crate. Never use it for a real host: the key, and with
/// it every wrapped secret, is lost when the process exits.
#[derive(Default)]
pub struct MemoryRootKeyStore {
    key: Mutex<Option<Zeroizing<Vec<u8>>>>,
    locked: Mutex<bool>,
}

impl std::fmt::Debug for MemoryRootKeyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemoryRootKeyStore(<redacted>)")
    }
}

impl MemoryRootKeyStore {
    /// Simulates a locked keychain: loads and saves fail until unlocked.
    pub fn set_locked(&self, locked: bool) {
        *self.locked.lock().unwrap_or_else(|p| p.into_inner()) = locked;
    }

    fn check_unlocked(&self) -> Result<()> {
        if *self.locked.lock().unwrap_or_else(|p| p.into_inner()) {
            return Err(SaqrError::internal("the keychain is locked"));
        }
        Ok(())
    }
}

impl RootKeyStore for MemoryRootKeyStore {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>> {
        self.check_unlocked()?;
        Ok(self.key.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn save(&self, key: &[u8]) -> Result<()> {
        self.check_unlocked()?;
        *self.key.lock().unwrap_or_else(|p| p.into_inner()) = Some(Zeroizing::new(key.to_vec()));
        Ok(())
    }
}
