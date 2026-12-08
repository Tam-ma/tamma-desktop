//! Account-scoped secret storage.
//!
//! SQLite holds only an opaque [`SecretRef`] (`backend + account + generation`); the secret
//! itself lives in a [`SecretVault`] backend. Rotation is *staged*: the new generation is
//! written first, the account row is committed pointing at it, and only then are older
//! generations pruned — a crash in between leaves the previous credential usable and the
//! orphan is removed on the next prune. Resolution is account-checked: a reference minted
//! for one account can never be resolved on behalf of another.
//!
//! Backends:
//! * [`FileVault`] — `0600` files under a `0700` directory outside the cache database
//!   (the same posture as the D3 provider vault). OS keychain / Secret Service backends plug
//!   in behind the same trait.
//! * [`MemoryVault`] — deterministic in-process backend for tests (with a lock switch to
//!   simulate a locked keychain).

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::error::{ConnectorError, Result};
use crate::ids::validate_account_id;

/// Largest credential accepted (PATs, OAuth refresh tokens, App private keys).
pub const MAX_SECRET_BYTES: usize = 16 * 1024;

/// A resolved credential. `Debug` never prints the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_SECRET_BYTES {
            return Err(ConnectorError::invalid(format!(
                "credential must be 1-{MAX_SECRET_BYTES} bytes"
            )));
        }
        if value.chars().any(|c| c == '\r' || c == '\n') {
            return Err(ConnectorError::invalid(
                "credential must not contain line breaks",
            ));
        }
        tamma_secrets::guard::remember(&value);
        Ok(Secret(value))
    }

    /// The raw value — only for building an outbound `Authorization` header.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The opaque handle persisted in the cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRef {
    pub backend: String,
    pub account_id: String,
    pub generation: u64,
    /// Where the secret lives when it is held by a secret provider (the OS keychain, or a
    /// reference the user pointed at). `None` for older `0600` file entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<tamma_secrets::SecretReference>,
}

impl SecretRef {
    /// A reference to a backend-local generation (no secret provider).
    pub fn local(backend: &str, account_id: &str, generation: u64) -> Self {
        Self {
            backend: backend.into(),
            account_id: account_id.into(),
            generation,
            reference: None,
        }
    }
}

/// A secret backend.
pub trait SecretVault: Send + Sync + std::fmt::Debug {
    /// Backend name recorded in references.
    fn backend(&self) -> &'static str;
    /// Writes `secret` as `generation` for `account_id` (does not activate it).
    fn stage(&self, account_id: &str, generation: u64, secret: &Secret) -> Result<SecretRef>;
    /// Resolves `reference` on behalf of `requester`; wrong-account resolution fails closed.
    fn resolve(&self, requester: &str, reference: &SecretRef) -> Result<Secret>;
    /// Removes every generation except `keep`.
    fn prune(&self, account_id: &str, keep: Option<u64>) -> Result<()>;
    /// Records a secret the user keeps elsewhere (e.g. 1Password) without copying it.
    fn adopt(
        &self,
        _account_id: &str,
        _generation: u64,
        _reference: &tamma_secrets::SecretReference,
    ) -> Result<SecretRef> {
        Err(ConnectorError::invalid(
            "secret references are not supported by this credential store",
        ))
    }
    /// Reads a secret reference the user supplied (before it is adopted).
    fn read_reference(&self, _reference: &tamma_secrets::SecretReference) -> Result<Secret> {
        Err(ConnectorError::invalid(
            "secret references are not supported by this credential store",
        ))
    }
    /// Copies an older entry into the preferred store, verified by reading it back. Returns the
    /// new reference, or `None` when there is nothing to migrate. Never deletes the old entry.
    fn migrate(&self, _old: &SecretRef, _secret: &Secret) -> Result<Option<SecretRef>> {
        Ok(None)
    }
    /// Removes older entries for an account whose row now points at a migrated reference.
    fn finish_migration(&self, _account_id: &str) -> Result<()> {
        Ok(())
    }
}

fn check_owner(backend: &str, requester: &str, reference: &SecretRef) -> Result<()> {
    if reference.account_id != requester {
        return Err(ConnectorError::conflict(
            crate::error::codes::SCOPE_DENIED,
            format!("credential reference belongs to another account (requested by `{requester}`)"),
        ));
    }
    if reference.backend != backend {
        return Err(ConnectorError::invalid(format!(
            "credential backend `{}` is not available",
            reference.backend
        )));
    }
    Ok(())
}

/// `0600` files under `<root>/<account_id>/cred-<generation>.secret`.
#[derive(Debug)]
pub struct FileVault {
    root: PathBuf,
}

impl FileVault {
    pub fn open(root: PathBuf) -> Result<Self> {
        secure_dir(&root)?;
        Ok(FileVault { root })
    }

    fn account_dir(&self, account_id: &str) -> Result<PathBuf> {
        validate_account_id(account_id)?;
        // Defense in depth: exactly one normal path component, directly under the root.
        let mut parts = std::path::Path::new(account_id).components();
        match (parts.next(), parts.next()) {
            (Some(std::path::Component::Normal(_)), None) => Ok(self.root.join(account_id)),
            _ => Err(ConnectorError::invalid(
                "account id must be a single path component",
            )),
        }
    }
}

impl SecretVault for FileVault {
    fn backend(&self) -> &'static str {
        "file"
    }

    fn stage(&self, account_id: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        let dir = self.account_dir(account_id)?;
        secure_dir(&dir)?;
        let path = dir.join(format!("cred-{generation}.secret"));
        let tmp = dir.join(format!(".stage-{}", uuid::Uuid::new_v4()));
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            #[cfg(windows)]
            windows_acl::restrict(&tmp, false)?;
            f.write_all(secret.expose().as_bytes())?;
            f.sync_all()?;
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(SecretRef::local(self.backend(), account_id, generation))
    }

    fn resolve(&self, requester: &str, reference: &SecretRef) -> Result<Secret> {
        check_owner(self.backend(), requester, reference)?;
        let path = self
            .account_dir(requester)?
            .join(format!("cred-{}.secret", reference.generation));
        match std::fs::read_to_string(path) {
            Ok(v) => Secret::new(v),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ConnectorError::coded(
                tamma_core::ErrorCode::NotFound,
                crate::error::codes::AUTH_EXPIRED,
                format!("credential for `{requester}` is missing; bind the account again"),
            )),
            Err(e) => Err(e.into()),
        }
    }

    fn prune(&self, account_id: &str, keep: Option<u64>) -> Result<()> {
        let dir = self.account_dir(account_id)?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let keep_name = keep.map(|g| format!("cred-{g}.secret"));
        let mut first_err: Option<std::io::Error> = None;
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    continue;
                }
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            // Only vault-owned files: `cred-<generation>.secret` and staging leftovers.
            let owned = name.starts_with(".stage-")
                || name
                    .strip_prefix("cred-")
                    .and_then(|r| r.strip_suffix(".secret"))
                    .is_some_and(|g| !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit()));
            if owned && Some(&name) != keep_name.as_ref() {
                if let Err(e) = std::fs::remove_file(entry.path()) {
                    if e.kind() != std::io::ErrorKind::NotFound && first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e.into());
        }
        if keep.is_none() {
            // Removing the directory itself is best-effort once every vault-owned file inside it
            // has been verified deleted (foreign non-vault files may legitimately remain).
            let _ = std::fs::remove_dir(&dir);
        }
        Ok(())
    }
}

/// Deterministic in-memory backend for tests.
#[derive(Debug, Default)]
pub struct MemoryVault {
    secrets: Mutex<HashMap<(String, u64), Secret>>,
    locked: Mutex<bool>,
}

impl MemoryVault {
    pub fn new() -> Self {
        Self::default()
    }

    /// Simulates a locked keychain: every operation fails until unlocked.
    pub fn set_locked(&self, locked: bool) {
        *self.locked.lock().unwrap_or_else(|p| p.into_inner()) = locked;
    }

    /// Stored generations for an account (test introspection).
    pub fn generations(&self, account_id: &str) -> Vec<u64> {
        let mut g: Vec<u64> = self
            .secrets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .filter(|(a, _)| a == account_id)
            .map(|(_, g)| *g)
            .collect();
        g.sort_unstable();
        g
    }

    fn check_unlocked(&self) -> Result<()> {
        if *self.locked.lock().unwrap_or_else(|p| p.into_inner()) {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::Internal,
                crate::error::codes::AUTH_EXPIRED,
                "the credential vault is locked",
            ));
        }
        Ok(())
    }
}

impl SecretVault for MemoryVault {
    fn backend(&self) -> &'static str {
        "memory"
    }

    fn stage(&self, account_id: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        self.check_unlocked()?;
        validate_account_id(account_id)?;
        self.secrets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((account_id.to_owned(), generation), secret.clone());
        Ok(SecretRef::local(self.backend(), account_id, generation))
    }

    fn resolve(&self, requester: &str, reference: &SecretRef) -> Result<Secret> {
        self.check_unlocked()?;
        check_owner(self.backend(), requester, reference)?;
        self.secrets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(requester.to_owned(), reference.generation))
            .cloned()
            .ok_or_else(|| {
                ConnectorError::coded(
                    tamma_core::ErrorCode::NotFound,
                    crate::error::codes::AUTH_EXPIRED,
                    format!("credential for `{requester}` is missing; bind the account again"),
                )
            })
    }

    fn prune(&self, account_id: &str, keep: Option<u64>) -> Result<()> {
        self.check_unlocked()?;
        self.secrets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(a, g), _| a != account_id || Some(*g) == keep);
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) fn secure_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

mod keychain;
pub use keychain::KeychainVault;

/// Replaces inherited permissions on `path` with an explicit, protected owner-only DACL.
#[cfg(windows)]
pub fn restrict_owner_only(path: &std::path::Path, directory: bool) -> std::io::Result<()> {
    windows_acl::restrict(path, directory)
}

#[cfg(windows)]
mod windows_acl;

#[cfg(windows)]
pub(crate) fn secure_dir(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    windows_acl::restrict(path, true)
}

#[cfg(test)]
#[path = "../tests/unit/vault_recovery.rs"]
mod vault_recovery;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_vault_prune_only_touches_its_own_files() {
        let dir = tempfile::tempdir().unwrap();
        let v = FileVault::open(dir.path().join("vault")).unwrap();
        v.stage("acct", 1, &Secret::new("fixture-secret-s1").unwrap())
            .unwrap();
        v.stage("acct", 2, &Secret::new("fixture-secret-s2").unwrap())
            .unwrap();
        let foreign = dir.path().join("vault/acct/notes.txt");
        std::fs::write(&foreign, "keep").unwrap();
        v.prune("acct", Some(2)).unwrap();
        assert!(foreign.exists());
        assert!(!dir.path().join("vault/acct/cred-1.secret").exists());
        assert!(dir.path().join("vault/acct/cred-2.secret").exists());
        assert!(v.prune("..", None).is_err());
        assert!(v
            .stage(".", 1, &Secret::new("fixture-secret-x1").unwrap())
            .is_err());
    }

    #[test]
    fn secret_debug_is_redacted() {
        let s = Secret::new("canary-token-123").unwrap();
        assert!(!format!("{s:?}").contains("canary"));
        assert!(Secret::new("a\nb").is_err());
        assert!(Secret::new("").is_err());
    }

    #[test]
    fn file_vault_staged_rotation_and_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let v = FileVault::open(dir.path().join("vault")).unwrap();
        let r1 = v
            .stage("acct-a", 1, &Secret::new("fixture-secret-one").unwrap())
            .unwrap();
        let r2 = v
            .stage("acct-a", 2, &Secret::new("fixture-secret-two").unwrap())
            .unwrap();
        assert_eq!(
            v.resolve("acct-a", &r1).unwrap().expose(),
            "fixture-secret-one"
        );
        // Wrong-account resolution fails closed.
        assert!(v.resolve("acct-b", &r2).is_err());
        v.prune("acct-a", Some(2)).unwrap();
        assert!(v.resolve("acct-a", &r1).is_err());
        assert_eq!(
            v.resolve("acct-a", &r2).unwrap().expose(),
            "fixture-secret-two"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("vault/acct-a/cred-2.secret"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        v.prune("acct-a", None).unwrap();
        assert!(v.resolve("acct-a", &r2).is_err());
    }

    #[test]
    fn memory_vault_lock() {
        let v = MemoryVault::new();
        let r = v
            .stage("a", 1, &Secret::new("fixture-secret-x1").unwrap())
            .unwrap();
        v.set_locked(true);
        assert!(v.resolve("a", &r).is_err());
        v.set_locked(false);
        assert_eq!(v.resolve("a", &r).unwrap().expose(), "fixture-secret-x1");
    }

    #[cfg(unix)]
    #[test]
    fn file_vault_prune_propagates_remove_errors() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let v = FileVault::open(dir.path().join("vault")).unwrap();
        v.stage("acct", 1, &Secret::new("fixture-secret-s1").unwrap())
            .unwrap();
        v.stage("acct", 2, &Secret::new("fixture-secret-s2").unwrap())
            .unwrap();

        let acct_dir = dir.path().join("vault/acct");
        // Make account dir read-only so unlinking cred-1.secret fails with EACCES.
        std::fs::set_permissions(&acct_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let prune_partial = v.prune("acct", Some(2));
        let prune_all = v.prune("acct", None);
        // Always restore permissions before asserting so tempdir cleans up cleanly.
        std::fs::set_permissions(&acct_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(
            prune_partial.is_err(),
            "prune(Some(2)) must fail when old secret file cannot be removed"
        );
        assert!(
            prune_all.is_err(),
            "prune(None) must fail when secret files cannot be removed"
        );
    }
}
