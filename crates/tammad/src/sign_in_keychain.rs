//! The OS keychain entry that holds the Tamma AI sign-in service's refresh token
//! ([`tamma_brain_client::oidc`]). Same store as the other Tamma secrets ([`crate::os_store`]),
//! scoped to this daemon's state root. The token never goes to a file, a log or an event.
//! Errors carry closed codes only.

use tamma_brain_client::{BrainClientError, BrainResult, IssuerVault};
use zeroize::Zeroizing;

pub(crate) const SERVICE: &str = "app.tamma.desktop.sign-in";

#[derive(Debug)]
pub(crate) struct SignInKeychain {
    /// Hash of the state root.
    scope: String,
}

impl SignInKeychain {
    pub(crate) fn for_state_root(root: &std::path::Path) -> Self {
        use sha2::{Digest, Sha256};
        Self {
            scope: hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes())),
        }
    }

    fn account(&self, key: &str) -> String {
        format!("{}/{key}", self.scope)
    }
}

fn unavailable(_: crate::os_store::StoreError) -> BrainClientError {
    BrainClientError::Local("keychain unavailable".into())
}

impl IssuerVault for SignInKeychain {
    fn get(&self, key: &str) -> BrainResult<Option<Zeroizing<String>>> {
        crate::os_store::get(SERVICE, &self.account(key)).map_err(unavailable)
    }
    fn set(&self, key: &str, value: &str) -> BrainResult<()> {
        crate::os_store::set(SERVICE, &self.account(key), value).map_err(unavailable)
    }
    fn delete(&self, key: &str) -> BrainResult<()> {
        crate::os_store::delete(SERVICE, &self.account(key)).map_err(unavailable)
    }
}
