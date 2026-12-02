//! The OS keychain behind provider accounts' secret variables (API keys for an account's
//! agent). Same mechanism as the Fast-decisions key ([`crate::decisions`]): the `keyring` crate
//! with macOS Keychain, Windows Credential Manager or the Linux Secret Service. Entries are
//! scoped to this daemon's state root, so two Tamma homes on one computer never share them.
//! Errors never include a value.
use tamma_providers::env_secrets::{keychain_unavailable, EnvSecretKey, EnvSecretStore};
use tamma_providers::HubError;

const SERVICE: &str = "app.tamma.desktop.provider-env";

#[derive(Debug)]
pub(crate) struct ProviderKeychain {
    /// Hash of the state root.
    scope: String,
}

impl ProviderKeychain {
    pub(crate) fn for_state_root(root: &std::path::Path) -> Self {
        use sha2::{Digest, Sha256};
        Self {
            scope: hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes())),
        }
    }

    fn entry(&self, key: &EnvSecretKey) -> Result<keyring::Entry, HubError> {
        keyring::Entry::new(SERVICE, &format!("{}/{}", self.scope, key.entry_name()))
            .map_err(|_| keychain_unavailable())
    }
}

impl EnvSecretStore for ProviderKeychain {
    fn backend(&self) -> &'static str {
        "os-keychain"
    }

    fn set(&self, key: &EnvSecretKey, value: &str) -> Result<(), HubError> {
        self.entry(key)?
            .set_password(value)
            .map_err(|_| keychain_unavailable())
    }

    fn get(&self, key: &EnvSecretKey) -> Result<Option<String>, HubError> {
        match self.entry(key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(keychain_unavailable()),
        }
    }

    fn delete(&self, key: &EnvSecretKey) -> Result<(), HubError> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(keychain_unavailable()),
        }
    }
}
