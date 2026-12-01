//! Private per-instance profiles and the instance-scoped credential vault (D3-1 AC2/AC4).
//!
//! Every instance owns `TAMMA_HOME/providers/<instance-id>/` (`0700`) with an isolated `home`,
//! XDG trees, temp dir, the vendor harness's own config dir (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
//! `GEMINI_HOME`) and a `secrets/` directory. Official harness logins therefore land inside the
//! account's private profile and never in the user's real `~`.
//!
//! Tamma-owned secrets (explicit API keys) are staged as `secrets/cred-<generation>.secret`
//! (`0600`). Replacement writes the new generation first and only then moves the registry
//! reference, so a failed write leaves the previous credential usable. A [`CredentialRef`] names
//! its owning instance: resolving it through any other instance fails.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::HubError;
use crate::ids::{DriverKind, ProviderInstanceId};
use crate::registry::CredentialRef;

/// The `providers/` directory under the daemon state root.
#[derive(Debug, Clone)]
pub struct ProfileLayout {
    root: PathBuf,
}

/// Resolved private directories for one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceProfile {
    pub root: PathBuf,
    pub home: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
    pub tmp: PathBuf,
    pub secrets: PathBuf,
    /// The vendor harness's official per-account directory, when it has one.
    pub driver_home: Option<PathBuf>,
}

pub(crate) fn validate_secret(secret: &str) -> Result<(), HubError> {
    if secret.is_empty() || secret.len() > 16 * 1024 {
        return Err(HubError::invalid("credential must be 1-16384 bytes"));
    }
    Ok(())
}

fn secure_dir(path: &Path) -> Result<(), HubError> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

impl ProfileLayout {
    pub fn new(root: PathBuf) -> Result<Self, HubError> {
        secure_dir(&root)?;
        Ok(ProfileLayout {
            root: tamma_core::paths::simplified(&root).to_owned(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn instance_dir(&self, id: &ProviderInstanceId) -> PathBuf {
        // Ids are validated path-safe slugs; folding keeps one directory per account.
        self.root.join(id.fold_key())
    }

    /// Resolves the profile paths without touching the filesystem.
    pub fn profile(&self, id: &ProviderInstanceId, driver: &DriverKind) -> InstanceProfile {
        let root = self.instance_dir(id);
        InstanceProfile {
            home: root.join("home"),
            config: root.join("xdg").join("config"),
            data: root.join("xdg").join("data"),
            cache: root.join("xdg").join("cache"),
            state: root.join("xdg").join("state"),
            tmp: root.join("tmp"),
            secrets: root.join("secrets"),
            driver_home: match driver {
                // Keep the locations these tools previously used under the private HOME.
                DriverKind::Cursor => Some(root.join("home/.cursor")),
                DriverKind::Pi => Some(root.join("home/.pi/agent")),
                _ => driver.profile_env_var().map(|_| root.join("driver-home")),
            },
            root,
        }
    }

    /// Creates the owner-only profile tree.
    pub fn ensure(
        &self,
        id: &ProviderInstanceId,
        driver: &DriverKind,
    ) -> Result<InstanceProfile, HubError> {
        let p = self.profile(id, driver);
        for dir in [
            &p.root, &p.home, &p.config, &p.data, &p.cache, &p.state, &p.tmp, &p.secrets,
        ] {
            secure_dir(dir)?;
        }
        if let Some(d) = &p.driver_home {
            secure_dir(d)?;
        }
        Ok(p)
    }

    /// Deletes an instance's whole profile (sign-out / removal cleanup). Idempotent.
    pub fn purge(&self, id: &ProviderInstanceId) -> Result<(), HubError> {
        match std::fs::remove_dir_all(self.instance_dir(id)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn secret_path(&self, id: &ProviderInstanceId, generation: u64) -> PathBuf {
        self.instance_dir(id)
            .join("secrets")
            .join(format!("cred-{generation}.secret"))
    }

    /// Stages a secret for `id` at `generation`, owner-only, fsynced.
    pub fn stage_secret(
        &self,
        id: &ProviderInstanceId,
        generation: u64,
        secret: &str,
    ) -> Result<CredentialRef, HubError> {
        validate_secret(secret)?;
        let dir = self.instance_dir(id).join("secrets");
        secure_dir(&dir)?;
        let path = self.secret_path(id, generation);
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
            f.write_all(secret.as_bytes())?;
            f.sync_all()?;
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(CredentialRef {
            backend: "file".into(),
            instance_id: id.clone(),
            generation,
        })
    }

    /// Resolves a reference on behalf of `requester`. Wrong-account resolution fails closed.
    pub fn resolve_secret(
        &self,
        requester: &ProviderInstanceId,
        reference: &CredentialRef,
    ) -> Result<String, HubError> {
        if reference.instance_id.fold_key() != requester.fold_key() {
            return Err(HubError::conflict(format!(
                "credential reference belongs to another account (requested by `{requester}`)"
            )));
        }
        if reference.backend != "file" {
            return Err(HubError::invalid("unsupported credential backend"));
        }
        std::fs::read_to_string(self.secret_path(requester, reference.generation)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                HubError::not_found(format!(
                    "credential for `{requester}` is missing; sign in again"
                ))
            } else {
                e.into()
            }
        })
    }

    /// Removes every staged secret generation except `keep` (post-switch reconciliation).
    pub fn prune_secrets(
        &self,
        id: &ProviderInstanceId,
        keep: Option<u64>,
    ) -> Result<(), HubError> {
        let dir = self.instance_dir(id).join("secrets");
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let keep_name = keep.map(|g| format!("cred-{g}.secret"));
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if Some(&name) != keep_name.as_ref() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_account_profiles_and_vault_are_isolated() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let a = ProviderInstanceId::parse("claude-work").unwrap();
        let b = ProviderInstanceId::parse("claude-personal").unwrap();
        let pa = layout.ensure(&a, &DriverKind::ClaudeAgent).unwrap();
        let pb = layout.ensure(&b, &DriverKind::ClaudeAgent).unwrap();
        assert_ne!(pa.home, pb.home);
        assert_ne!(pa.driver_home, pb.driver_home);
        assert!(pa.driver_home.as_ref().unwrap().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&pa.root).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        let ra = layout.stage_secret(&a, 1, "fake-secret-a").unwrap();
        let rb = layout.stage_secret(&b, 1, "fake-secret-b").unwrap();
        assert_eq!(layout.resolve_secret(&a, &ra).unwrap(), "fake-secret-a");
        assert_eq!(layout.resolve_secret(&b, &rb).unwrap(), "fake-secret-b");
        // Wrong-account resolution fails.
        assert!(layout.resolve_secret(&b, &ra).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = pa.secrets.join("cred-1.secret");
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Replacement: new generation staged, old pruned only after the switch.
        let ra2 = layout.stage_secret(&a, 2, "fake-secret-a2").unwrap();
        assert_eq!(layout.resolve_secret(&a, &ra).unwrap(), "fake-secret-a");
        layout.prune_secrets(&a, Some(2)).unwrap();
        assert!(layout.resolve_secret(&a, &ra).is_err());
        assert_eq!(layout.resolve_secret(&a, &ra2).unwrap(), "fake-secret-a2");

        // Purging one account leaves the other intact.
        layout.purge(&a).unwrap();
        layout.purge(&a).unwrap();
        assert!(!pa.root.exists());
        assert_eq!(layout.resolve_secret(&b, &rb).unwrap(), "fake-secret-b");
    }
}
