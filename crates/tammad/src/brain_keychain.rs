//! Where the Tamma AI seat sign-in and the Brain device private key are kept: two items in the
//! OS credential store ([`crate::os_store`]: the macOS login keychain through the Security
//! framework, Windows Credential Manager or the Secret Service), scoped to this daemon's state
//! root. Never a file (they replaced `brain/session.dat` and `brain/device.key`), a log or an
//! event. Errors carry no value: every store failure is
//! [`BrainClientError::KeychainUnavailable`], which IPC reports as
//! [`crate::CODE_KEYCHAIN_UNAVAILABLE`].

use tamma_brain_client::{BrainClientError, BrainResult, SeatVault};
use zeroize::Zeroizing;

/// The credential store service; the account is `<state-root scope>/<item>`.
pub(crate) const SERVICE: &str = "app.tamma.desktop.brain";

#[derive(Debug)]
pub(crate) struct BrainKeychain {
    /// [`crate::decisions::keychain::scope`] of the state root.
    scope: String,
}

impl BrainKeychain {
    pub(crate) fn for_state_root(root: &std::path::Path) -> Self {
        Self {
            scope: crate::decisions::keychain::scope(root),
        }
    }

    fn account(&self, item: &str) -> String {
        format!("{}/{item}", self.scope)
    }
}

fn unavailable(_: crate::os_store::StoreError) -> BrainClientError {
    BrainClientError::KeychainUnavailable
}

impl SeatVault for BrainKeychain {
    fn get(&self, item: &str) -> BrainResult<Option<Zeroizing<String>>> {
        crate::os_store::get(SERVICE, &self.account(item)).map_err(unavailable)
    }
    fn set(&self, item: &str, value: &str) -> BrainResult<()> {
        crate::os_store::set(SERVICE, &self.account(item), value).map_err(unavailable)
    }
    fn delete(&self, item: &str) -> BrainResult<()> {
        crate::os_store::delete(SERVICE, &self.account(item)).map_err(unavailable)
    }
}
