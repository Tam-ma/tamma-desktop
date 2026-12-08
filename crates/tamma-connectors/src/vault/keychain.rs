//! Connector credentials in the OS keychain, through the shared secret-provider layer.
//!
//! New credentials go to this computer's credential store as `connector.<account>.<generation>`.
//! Older `0600` file entries keep resolving through the legacy [`FileVault`](super::FileVault)
//! until [`SecretVault::migrate`] copies them over (verified by reading back) and the account row
//! is switched with a compare-and-set; only then does [`SecretVault::finish_migration`] delete
//! the file. A reference the user points at (e.g. 1Password) is adopted, never copied or deleted.
//!
//! Where this computer has no credential store (headless Linux without Secret Service), new
//! credentials fall back to the file vault so connecting still works.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tamma_secrets::{SecretReference, SecretRegistry, SecretValue};

use super::{Secret, SecretRef, SecretVault};
use crate::error::{ConnectorError, Result};
use crate::ids::validate_account_id;

/// Backend name recorded in references this vault creates.
pub const BACKEND: &str = "keychain";

#[derive(Debug)]
pub struct KeychainVault {
    registry: Arc<SecretRegistry>,
    legacy: Arc<dyn SecretVault>,
    /// `<account>.gens`: generations this vault stored in the keychain (no secrets), so pruning
    /// can find them without listing the keychain.
    index_dir: PathBuf,
    index_lock: Mutex<()>,
}

fn key(account_id: &str, generation: u64) -> String {
    format!("connector.{account_id}.{generation}")
}

impl KeychainVault {
    pub fn open(
        registry: Arc<SecretRegistry>,
        legacy: Arc<dyn SecretVault>,
        index_dir: PathBuf,
    ) -> Result<Self> {
        super::secure_dir(&index_dir)?;
        Ok(Self {
            registry,
            legacy,
            index_dir,
            index_lock: Mutex::new(()),
        })
    }

    fn index_path(&self, account_id: &str) -> Result<PathBuf> {
        validate_account_id(account_id)?;
        Ok(self.index_dir.join(format!("{account_id}.gens")))
    }

    fn read_index(&self, account_id: &str) -> Result<Vec<u64>> {
        match std::fs::read_to_string(self.index_path(account_id)?) {
            Ok(s) => Ok(s.lines().filter_map(|l| l.trim().parse().ok()).collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn write_index(&self, account_id: &str, gens: &[u64]) -> Result<()> {
        let path = self.index_path(account_id)?;
        if gens.is_empty() {
            match std::fs::remove_file(&path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
        let tmp = self
            .index_dir
            .join(format!(".{account_id}.{}", uuid::Uuid::new_v4()));
        {
            let mut f = std::fs::File::create(&tmp)?;
            for g in gens {
                writeln!(f, "{g}")?;
            }
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

fn to_secret(v: SecretValue) -> Result<Secret> {
    Secret::new(v.expose())
}

impl SecretVault for KeychainVault {
    fn backend(&self) -> &'static str {
        BACKEND
    }

    fn stage(&self, account_id: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        validate_account_id(account_id)?;
        if self.registry.default_store().is_none() {
            return self.legacy.stage(account_id, generation, secret);
        }
        let _guard = self.index_lock.lock().unwrap_or_else(|p| p.into_inner());
        // Index first: a crash after the write leaves an entry prune can still find.
        let mut gens = self.read_index(account_id)?;
        if !gens.contains(&generation) {
            gens.push(generation);
            self.write_index(account_id, &gens)?;
        }
        let value = SecretValue::new(secret.expose())?;
        let reference = self.registry.store(&key(account_id, generation), &value)?;
        Ok(SecretRef {
            backend: BACKEND.into(),
            account_id: account_id.into(),
            generation,
            reference: Some(reference),
        })
    }

    fn resolve(&self, requester: &str, reference: &SecretRef) -> Result<Secret> {
        if reference.account_id != requester {
            return Err(ConnectorError::conflict(
                crate::error::codes::SCOPE_DENIED,
                format!(
                    "credential reference belongs to another account (requested by `{requester}`)"
                ),
            ));
        }
        match &reference.reference {
            Some(r) => to_secret(self.registry.resolve(r)?),
            None => self.legacy.resolve(requester, reference),
        }
    }

    fn prune(&self, account_id: &str, keep: Option<u64>) -> Result<()> {
        let _guard = self.index_lock.lock().unwrap_or_else(|p| p.into_inner());
        let gens = self.read_index(account_id)?;
        let mut kept = Vec::new();
        let mut first_err = None;
        for g in gens {
            if Some(g) == keep {
                kept.push(g);
                continue;
            }
            let result = self
                .registry
                .stored_reference(&key(account_id, g))
                .and_then(|r| self.registry.delete_owned(&r));
            if let Err(e) = result {
                kept.push(g);
                first_err.get_or_insert(e);
            }
        }
        self.write_index(account_id, &kept)?;
        self.legacy.prune(account_id, keep)?;
        match first_err {
            Some(e) => Err(e.into()),
            None => Ok(()),
        }
    }

    fn adopt(
        &self,
        account_id: &str,
        generation: u64,
        reference: &SecretReference,
    ) -> Result<SecretRef> {
        validate_account_id(account_id)?;
        self.registry.validate_user_reference(reference)?;
        Ok(SecretRef {
            backend: BACKEND.into(),
            account_id: account_id.into(),
            generation,
            reference: Some(reference.clone()),
        })
    }

    fn read_reference(&self, reference: &SecretReference) -> Result<Secret> {
        to_secret(self.registry.resolve_user_reference(reference)?)
    }

    fn migrate(&self, old: &SecretRef, secret: &Secret) -> Result<Option<SecretRef>> {
        if old.reference.is_some() || self.registry.default_store().is_none() {
            return Ok(None);
        }
        // `stage` verifies the copy by reading it back before returning.
        let new = self.stage(&old.account_id, old.generation, secret)?;
        if new.reference.is_none() {
            return Ok(None);
        }
        let back = self.resolve(&old.account_id, &new)?;
        if back.expose() != secret.expose() {
            return Err(ConnectorError::internal(
                "the keychain did not keep the credential",
            ));
        }
        Ok(Some(new))
    }

    fn finish_migration(&self, account_id: &str) -> Result<()> {
        self.legacy.prune(account_id, None)
    }
}
