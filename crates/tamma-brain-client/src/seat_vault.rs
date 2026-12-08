//! Where the seat sign-in and the device private key are kept: the OS keychain, never a file.
//!
//! [`SeatVault`] holds two items for one data folder:
//! * [`SESSION_ITEM`]: the seat sign-in ([`crate::device::SessionStore`]).
//! * [`DEVICE_SEED_ITEM`]: the Ed25519 device private seed ([`crate::device::DeviceIdentity`]).
//!
//! tammad gives the Brain client its OS keychain store (the macOS login keychain through the
//! Security framework, Windows Credential Manager or the Secret Service), scoped to its state
//! root. Test binaries get [`MemorySeatVault`] and never reach the real keychain. Anything else
//! gets [`NoSeatVault`], which fails closed: a locked or missing keychain is
//! [`BrainClientError::KeychainUnavailable`], and nothing is ever written to a file instead.
//!
//! Values are `Zeroizing` and implementations never log, print or return them in errors.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use zeroize::Zeroizing;

use crate::error::{BrainClientError, BrainResult};

/// The vault item that holds the seat sign-in (it replaced `brain/session.dat`).
pub const SESSION_ITEM: &str = "seat-session";
/// The vault item that holds the device private seed (it replaced `brain/device.key`).
pub const DEVICE_SEED_ITEM: &str = "device-seed";

/// The store for this data folder's seat sign-in and device private seed.
///
/// Every failure to reach the store (locked, missing, refused) is
/// [`BrainClientError::KeychainUnavailable`]; a missing item is `Ok(None)`.
pub trait SeatVault: Send + Sync + std::fmt::Debug {
    fn get(&self, item: &str) -> BrainResult<Option<Zeroizing<String>>>;
    /// Saves or replaces the item.
    fn set(&self, item: &str, value: &str) -> BrainResult<()>;
    /// Deleting a missing item succeeds.
    fn delete(&self, item: &str) -> BrainResult<()>;
}

/// No store: every call fails closed with [`BrainClientError::KeychainUnavailable`]. The
/// default outside test binaries, so a Brain client nobody gave a keychain can never fall back
/// to files.
#[derive(Debug, Default)]
pub struct NoSeatVault;

impl SeatVault for NoSeatVault {
    fn get(&self, _item: &str) -> BrainResult<Option<Zeroizing<String>>> {
        Err(BrainClientError::KeychainUnavailable)
    }
    fn set(&self, _item: &str, _value: &str) -> BrainResult<()> {
        Err(BrainClientError::KeychainUnavailable)
    }
    fn delete(&self, _item: &str) -> BrainResult<()> {
        Err(BrainClientError::KeychainUnavailable)
    }
}

/// An in-memory keychain for tests, with a switch that makes it act locked.
#[derive(Default)]
pub struct MemorySeatVault {
    items: Mutex<HashMap<String, Zeroizing<String>>>,
    locked: AtomicBool,
}

impl std::fmt::Debug for MemorySeatVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemorySeatVault")
            .field("locked", &self.locked.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

type Shared = Mutex<HashMap<PathBuf, Arc<MemorySeatVault>>>;

impl MemorySeatVault {
    pub fn new() -> Self {
        Self::default()
    }

    /// The in-memory vault of the data folder `dir`, shared by everything in this process
    /// that opens that folder: like the real keychain, it outlives one `BrainService`, so a
    /// test can reopen a folder and find its sign-in.
    pub fn for_dir(dir: &Path) -> Arc<Self> {
        static SHARED: OnceLock<Shared> = OnceLock::new();
        let mut shared = SHARED
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.entry(dir.to_path_buf()).or_default().clone()
    }

    /// While locked, every call fails with [`BrainClientError::KeychainUnavailable`].
    pub fn set_locked(&self, locked: bool) {
        self.locked.store(locked, Ordering::SeqCst);
    }

    /// Whether the item is stored (ignores the lock; for test assertions).
    pub fn contains(&self, item: &str) -> bool {
        self.items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(item)
    }

    fn open(&self) -> BrainResult<std::sync::MutexGuard<'_, HashMap<String, Zeroizing<String>>>> {
        if self.locked.load(Ordering::SeqCst) {
            return Err(BrainClientError::KeychainUnavailable);
        }
        Ok(self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

impl SeatVault for MemorySeatVault {
    fn get(&self, item: &str) -> BrainResult<Option<Zeroizing<String>>> {
        Ok(self.open()?.get(item).cloned())
    }
    fn set(&self, item: &str, value: &str) -> BrainResult<()> {
        self.open()?
            .insert(item.to_owned(), Zeroizing::new(value.to_owned()));
        Ok(())
    }
    fn delete(&self, item: &str) -> BrainResult<()> {
        self.open()?.remove(item);
        Ok(())
    }
}

/// The vault a Brain client gets when its owner names none: a test binary's in-memory vault
/// for `dir`, and otherwise [`NoSeatVault`] (fail closed).
pub fn default_for(dir: &Path) -> Arc<dyn SeatVault> {
    if tamma_core::os_keychain::is_test_harness() {
        MemorySeatVault::for_dir(dir)
    } else {
        Arc::new(NoSeatVault)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_vault_fails_closed_and_keeps_its_items() {
        let vault = MemorySeatVault::new();
        vault.set(SESSION_ITEM, "fixture").unwrap();
        vault.set_locked(true);
        assert_eq!(
            vault.get(SESSION_ITEM).unwrap_err(),
            BrainClientError::KeychainUnavailable
        );
        assert!(vault.set(SESSION_ITEM, "other").is_err());
        assert!(vault.delete(SESSION_ITEM).is_err());
        assert!(vault.contains(SESSION_ITEM));
        vault.set_locked(false);
        assert_eq!(
            vault.get(SESSION_ITEM).unwrap().unwrap().as_str(),
            "fixture"
        );
        assert!(!format!("{vault:?}").contains("fixture"));
        for e in [
            NoSeatVault.get(SESSION_ITEM).unwrap_err(),
            NoSeatVault.set(SESSION_ITEM, "x").unwrap_err(),
            NoSeatVault.delete(SESSION_ITEM).unwrap_err(),
        ] {
            assert_eq!(e.stable_code(), "BRAIN.KEYCHAIN_UNAVAILABLE");
        }
    }

    #[test]
    fn a_folder_shares_its_vault_and_another_folder_does_not() {
        let a = MemorySeatVault::for_dir(Path::new("fixture-a"));
        a.set(DEVICE_SEED_ITEM, "seed").unwrap();
        assert!(MemorySeatVault::for_dir(Path::new("fixture-a")).contains(DEVICE_SEED_ITEM));
        assert!(!MemorySeatVault::for_dir(Path::new("fixture-b")).contains(DEVICE_SEED_ITEM));
    }
}
