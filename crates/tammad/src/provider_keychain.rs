//! The OS keychain behind provider accounts' secret variables (API keys for an account's
//! agent). Same mechanism as the Fast-decisions key ([`crate::decisions`]): the `keyring` crate
//! with macOS Keychain, Windows Credential Manager or the Linux Secret Service. Entries are
//! scoped to this daemon's state root, so two Tamma homes on one computer never share them.
//! Errors never include a value.
use tamma_providers::env_secrets::{keychain_unavailable, EnvSecretKey, EnvSecretStore};
use tamma_providers::HubError;

pub(crate) const SERVICE: &str = "app.tamma.desktop.provider-env";
/// Windows Credential Manager keeps at most 2,560 bytes per entry, and values are stored as
/// UTF-16: 1,280 characters.
const WINDOWS_MAX_CHARS: usize = 1280;

fn too_long(var: &str) -> HubError {
    HubError::invalid(format!(
        "The value of {var} is too long for Windows Credential Manager (at most {WINDOWS_MAX_CHARS} characters)."
    ))
}

/// Refuses a value Windows Credential Manager can't hold, before trying. Never repeats it.
fn check_size(var: &str, value: &str, windows: bool) -> Result<(), HubError> {
    if windows && value.encode_utf16().count() > WINDOWS_MAX_CHARS {
        return Err(too_long(var));
    }
    Ok(())
}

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
        tamma_core::os_keychain::forbid_in_tests(SERVICE);
        keyring::Entry::new(SERVICE, &format!("{}/{}", self.scope, key.entry_name()))
            .map_err(|_| keychain_unavailable())
    }
}

impl EnvSecretStore for ProviderKeychain {
    fn backend(&self) -> &'static str {
        "os-keychain"
    }

    fn set(&self, key: &EnvSecretKey, value: &str) -> Result<(), HubError> {
        check_size(&key.var, value, cfg!(windows))?;
        self.entry(key)?.set_password(value).map_err(|e| match e {
            // A size limit, not a missing keychain. The error names the field, not the value.
            keyring::Error::TooLong(..) => too_long(&key.var),
            _ => keychain_unavailable(),
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_too_long_for_windows_is_refused_plainly_without_repeating_it() {
        let value = "sk-canary-".repeat(200);
        check_size("Z_AI_API_KEY", &value[..WINDOWS_MAX_CHARS], true).unwrap();
        let err = check_size("Z_AI_API_KEY", &value, true).unwrap_err();
        assert!(err.message.contains("too long"), "{}", err.message);
        assert!(err.message.contains("Z_AI_API_KEY"));
        assert!(!err.message.contains("canary"));
        assert!(!err.message.contains("keychain"));
        // Other systems take it.
        check_size("Z_AI_API_KEY", &value, false).unwrap();
    }
}
