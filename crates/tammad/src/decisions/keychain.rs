//! The OS credential store behind the daemon's own keys, scoped to one daemon state root.
//!
//! * [`Keychain`]: a dedicated single-slot vault in the OS credential store
//!   ([`crate::os_store`]): the Saqr root key.
//! * [`DecisionKeyStore`]: the Fast-decisions (Jev) key as a secret reference. A small file
//!   (`<state>/secrets/decision-key.json`, no secret in it) records the [`SecretReference`] the
//!   key is read from: an entry Tamma stored in this computer's keychain (through the daemon's
//!   [`SecretRegistry`], whose keychain is [`crate::os_store`] too), or a reference the user
//!   points at (1Password). Before this file existed the key lived in the keychain item
//!   [`SERVICE`]`/<scope>`; that item is already a valid keychain reference, so the first load
//!   just records it — nothing is copied and nothing is deleted.
//!
//! Replacing the key stores the new value under a different entry, verifies it reads back,
//! switches the reference, and only then deletes the previous Tamma-owned entry.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use tamma_connectors::{
    vault::{Secret, SecretRef, SecretVault},
    ConnectorError, Result,
};
use tamma_core::ErrorCode;
use tamma_secrets::{SecretErrorKind, SecretReference, SecretRegistry, SecretValue};
/// The keychain service of the Fast-decisions (Jev) key; the account is the state-root scope.
pub(crate) const SERVICE: &str = "app.tamma.desktop.jev";
/// The keychain service of the Saqr root key; the account is the state-root scope.
pub(crate) const SAQR_SERVICE: &str = "app.tamma.desktop.saqr";

/// The keychain account of a state root: a digest of its path, so no path is stored.
pub(crate) fn scope(state_root: &Path) -> String {
    hex::encode(Sha256::digest(state_root.as_os_str().as_encoded_bytes()))
}

/// One keychain item (`service`, account = state-root scope) seen as a vault slot `slot`,
/// generation 1.
#[derive(Debug)]
pub(crate) struct Keychain {
    service: &'static str,
    slot: &'static str,
    scope: String,
}
impl Keychain {
    /// The Fast-decisions (Jev) key's older single slot ([`SERVICE`]) of the state root
    /// `scope`. The key itself is now read through [`DecisionKeyStore`], which adopts this item.
    #[cfg(test)]
    pub(crate) fn jev(scope: String) -> Self {
        Keychain {
            service: SERVICE,
            slot: "jev",
            scope,
        }
    }
    /// The Saqr root key of the state root `scope`.
    pub(crate) fn saqr(scope: String) -> Self {
        Keychain {
            service: SAQR_SERVICE,
            slot: crate::saqr_key::SLOT,
            scope,
        }
    }
    fn check(&self, account: &str, generation: u64) -> Result<()> {
        if account != self.slot || generation != 1 {
            return Err(ConnectorError::invalid(
                "invalid keychain credential reference",
            ));
        }
        Ok(())
    }
}
fn unavailable(_: crate::os_store::StoreError) -> ConnectorError {
    ConnectorError::new(ErrorCode::Internal, "OS credential store unavailable")
}
impl SecretVault for Keychain {
    fn backend(&self) -> &'static str {
        "os-keychain"
    }
    fn stage(&self, account: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        self.check(account, generation)?;
        crate::os_store::set(self.service, &self.scope, secret.expose()).map_err(unavailable)?;
        Ok(SecretRef::local(self.backend(), account, generation))
    }
    fn resolve(&self, account: &str, r: &SecretRef) -> Result<Secret> {
        if r.backend != self.backend() || r.account_id != account {
            return Err(ConnectorError::invalid(
                "keychain credential scope mismatch",
            ));
        }
        self.check(account, r.generation)?;
        match crate::os_store::get(self.service, &self.scope).map_err(unavailable)? {
            Some(value) => Secret::new(value.as_str()),
            None => Err(ConnectorError::new(
                ErrorCode::NotFound,
                "keychain item is absent",
            )),
        }
    }
    fn prune(&self, account: &str, keep: Option<u64>) -> Result<()> {
        self.check(account, 1)?;
        if keep != Some(1) {
            crate::os_store::delete(self.service, &self.scope).map_err(unavailable)?;
        }
        Ok(())
    }
}

/// Keychain service the key used before secret references.
pub(crate) const LEGACY_SERVICE: &str = SERVICE;
const BACKEND: &str = "secrets";
/// Two alternating entries, so a replacement never overwrites the key it replaces.
const KEYS: [&str; 2] = ["decisions.jev.a", "decisions.jev.b"];

#[derive(Debug)]
pub(crate) struct DecisionKeyStore {
    registry: Arc<SecretRegistry>,
    path: PathBuf,
    legacy: SecretReference,
    lock: Mutex<()>,
}

impl DecisionKeyStore {
    pub fn new(registry: Arc<SecretRegistry>, secrets_dir: PathBuf, scope: &str) -> Self {
        Self {
            registry,
            path: secrets_dir.join("decision-key.json"),
            legacy: SecretReference {
                provider: tamma_secrets::keychain::ID.into(),
                reference: tamma_secrets::keychain::reference_for(LEGACY_SERVICE, scope),
            },
            lock: Mutex::new(()),
        }
    }

    fn check(account: &str, generation: u64) -> Result<()> {
        if account != "jev" || generation != 1 {
            return Err(ConnectorError::invalid(
                "invalid decision credential reference",
            ));
        }
        Ok(())
    }

    fn saved_reference(&self) -> Result<Option<SecretReference>> {
        match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|_| {
                ConnectorError::internal("the saved decision key reference is damaged")
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn record(&self, r: Option<&SecretReference>) -> Result<()> {
        match r {
            None => match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
            },
            Some(r) => {
                let dir = self
                    .path
                    .parent()
                    .ok_or_else(|| ConnectorError::internal("no secrets folder"))?;
                std::fs::create_dir_all(dir)?;
                let tmp = dir.join(format!(".decision-key.{}", uuid::Uuid::new_v4()));
                std::fs::write(&tmp, serde_json::to_vec(r)?)?;
                std::fs::rename(&tmp, &self.path)?;
                Ok(())
            }
        }
    }

    /// The reference the key is read from: the recorded one, else the older keychain entry
    /// (recorded on first sight), else `None`.
    pub fn current(&self) -> Result<Option<SecretReference>> {
        if let Some(r) = self.saved_reference()? {
            return Ok(Some(r));
        }
        match self.registry.resolve(&self.legacy) {
            Ok(_) => {
                self.record(Some(&self.legacy))?;
                Ok(Some(self.legacy.clone()))
            }
            Err(e) if e.kind == SecretErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Switches to `new` and deletes the previous entry if Tamma created it.
    fn switch(
        &self,
        previous: Option<SecretReference>,
        new: Option<&SecretReference>,
    ) -> Result<()> {
        self.record(new)?;
        if let Some(old) = previous.filter(|old| Some(old) != new) {
            if let Err(e) = self.registry.delete_owned(&old) {
                tracing::warn!(kind = ?e.kind, "removing the previous Fast decisions key entry failed");
            }
        }
        Ok(())
    }
}

impl SecretVault for DecisionKeyStore {
    fn backend(&self) -> &'static str {
        BACKEND
    }

    fn stage(&self, account: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        Self::check(account, generation)?;
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let previous = self.current()?;
        let previous_key = previous.as_ref().and_then(|p| {
            KEYS.iter()
                .find(|k| self.registry.stored_reference(k).ok().as_ref() == Some(p))
        });
        let key = if previous_key == Some(&KEYS[0]) {
            KEYS[1]
        } else {
            KEYS[0]
        };
        // `store` reads the value back before returning.
        let new = self
            .registry
            .store(key, &SecretValue::new(secret.expose())?)?;
        self.switch(previous, Some(&new))?;
        Ok(SecretRef {
            backend: BACKEND.into(),
            account_id: account.into(),
            generation,
            reference: Some(new),
        })
    }

    fn adopt(
        &self,
        account: &str,
        generation: u64,
        reference: &SecretReference,
    ) -> Result<SecretRef> {
        Self::check(account, generation)?;
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.registry.resolve_user_reference(reference)?;
        let previous = self.current()?;
        self.switch(previous, Some(reference))?;
        Ok(SecretRef {
            backend: BACKEND.into(),
            account_id: account.into(),
            generation,
            reference: Some(reference.clone()),
        })
    }

    fn read_reference(&self, reference: &SecretReference) -> Result<Secret> {
        Secret::new(self.registry.resolve_user_reference(reference)?.expose())
    }

    fn resolve(&self, account: &str, r: &SecretRef) -> Result<Secret> {
        Self::check(account, r.generation)?;
        let current = self
            .current()?
            .ok_or_else(|| ConnectorError::new(ErrorCode::NotFound, "decision key is absent"))?;
        Secret::new(self.registry.resolve(&current)?.expose())
    }

    fn prune(&self, account: &str, keep: Option<u64>) -> Result<()> {
        Self::check(account, 1)?;
        if keep == Some(1) {
            return Ok(());
        }
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let previous = self.current()?;
        self.switch(previous, None)?;
        // The older entry too, when the recorded reference had already moved on.
        let _ = self.registry.delete_owned(&self.legacy);
        Ok(())
    }
}

#[cfg(test)]
#[path = "keychain/tests/slot.rs"]
mod slot_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use tamma_secrets::keychain::{KeychainProvider, MemoryKeychain};
    use tamma_secrets::onepassword::{OnePasswordProvider, ScriptedOp};

    fn fixture() -> (tempfile::TempDir, Arc<MemoryKeychain>, DecisionKeyStore) {
        let dir = tempfile::tempdir().unwrap();
        let mem = Arc::new(MemoryKeychain::default());
        let mut op = ScriptedOp {
            installed: true,
            signed_in: true,
            ..Default::default()
        };
        op.items
            .insert("op://Dev/Jev/key".into(), "ts_op_fake_key_5555".into());
        let reg = Arc::new(
            SecretRegistry::new(vec![
                Arc::new(KeychainProvider::new(mem.clone(), "scope")),
                Arc::new(OnePasswordProvider::new(Arc::new(op))),
            ])
            .unwrap(),
        );
        let store = DecisionKeyStore::new(reg, dir.path().join("secrets"), "scopehash");
        (dir, mem, store)
    }

    fn any() -> SecretRef {
        SecretRef::local(BACKEND, "jev", 1)
    }

    #[test]
    fn existing_entry_is_pointed_at_not_copied() {
        let (_d, mem, store) = fixture();
        mem.insert(LEGACY_SERVICE, "scopehash", "ts_legacy_fake_key_1111");
        assert_eq!(
            store.resolve("jev", &any()).unwrap().expose(),
            "ts_legacy_fake_key_1111"
        );
        assert_eq!(store.saved_reference().unwrap().unwrap(), store.legacy);
        assert_eq!(mem.len(), 1, "nothing copied");
        // Idempotent: a second load reads the same entry.
        assert_eq!(
            store.resolve("jev", &any()).unwrap().expose(),
            "ts_legacy_fake_key_1111"
        );
        assert!(mem.contains(LEGACY_SERVICE, "scopehash"));
    }

    #[test]
    fn replacing_verifies_then_removes_the_old_owned_entry() {
        let (_d, mem, store) = fixture();
        mem.insert(LEGACY_SERVICE, "scopehash", "ts_legacy_fake_key_1111");
        store
            .stage("jev", 1, &Secret::new("ts_new_fake_key_2222").unwrap())
            .unwrap();
        assert_eq!(
            store.resolve("jev", &any()).unwrap().expose(),
            "ts_new_fake_key_2222"
        );
        assert!(!mem.contains(LEGACY_SERVICE, "scopehash"));
        store
            .stage("jev", 1, &Secret::new("ts_new_fake_key_3333").unwrap())
            .unwrap();
        assert_eq!(
            store.resolve("jev", &any()).unwrap().expose(),
            "ts_new_fake_key_3333"
        );
        assert_eq!(mem.len(), 1);
        // A locked keychain keeps the current key.
        mem.set_available(false);
        assert!(store
            .stage("jev", 1, &Secret::new("ts_new_fake_key_4444").unwrap())
            .is_err());
        mem.set_available(true);
        assert_eq!(
            store.resolve("jev", &any()).unwrap().expose(),
            "ts_new_fake_key_3333"
        );
    }

    #[test]
    fn a_1password_reference_is_adopted_and_never_deleted() {
        let (_d, mem, store) = fixture();
        store
            .stage("jev", 1, &Secret::new("ts_new_fake_key_2222").unwrap())
            .unwrap();
        let op = SecretReference::new("one_password", "op://Dev/Jev/key").unwrap();
        store.adopt("jev", 1, &op).unwrap();
        assert!(mem.is_empty(), "the replaced keychain entry is removed");
        assert_eq!(
            store.resolve("jev", &any()).unwrap().expose(),
            "ts_op_fake_key_5555"
        );
        store.prune("jev", None).unwrap();
        assert_eq!(
            store.resolve("jev", &any()).unwrap_err().code,
            tamma_core::ErrorCode::NotFound
        );
        let missing = SecretReference::new("one_password", "op://Dev/Jev/none").unwrap();
        assert!(store.adopt("jev", 1, &missing).is_err());
    }
}
