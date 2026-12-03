//! Dedicated single-slot OS keychain vaults, scoped to one daemon state root: the
//! Fast-decisions (Jev) key and the Saqr root key.
use std::path::Path;

use sha2::{Digest, Sha256};
use tamma_connectors::{
    vault::{Secret, SecretRef, SecretVault},
    ConnectorError, Result,
};
use tamma_core::ErrorCode;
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
    pub(crate) fn jev(scope: String) -> Self {
        Keychain {
            service: SERVICE,
            slot: "jev",
            scope,
        }
    }
    pub(crate) fn saqr(scope: String) -> Self {
        Keychain {
            service: SAQR_SERVICE,
            slot: crate::saqr_key::SLOT,
            scope,
        }
    }
    fn entry(&self, account: &str, generation: u64) -> Result<keyring::Entry> {
        if account != self.slot || generation != 1 {
            return Err(ConnectorError::invalid(
                "invalid keychain credential reference",
            ));
        }
        tamma_core::os_keychain::forbid_in_tests(self.service);
        keyring::Entry::new(self.service, &self.scope).map_err(error)
    }
}
fn error(e: keyring::Error) -> ConnectorError {
    if matches!(e, keyring::Error::NoEntry) {
        ConnectorError::new(ErrorCode::NotFound, "keychain item is absent")
    } else {
        ConnectorError::new(ErrorCode::Internal, "OS credential store unavailable")
    }
}
impl SecretVault for Keychain {
    fn backend(&self) -> &'static str {
        "os-keychain"
    }
    fn stage(&self, account: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        self.entry(account, generation)?
            .set_password(secret.expose())
            .map_err(error)?;
        Ok(SecretRef {
            backend: self.backend().into(),
            account_id: account.into(),
            generation,
        })
    }
    fn resolve(&self, account: &str, r: &SecretRef) -> Result<Secret> {
        if r.backend != self.backend() || r.account_id != account {
            return Err(ConnectorError::invalid(
                "keychain credential scope mismatch",
            ));
        }
        Secret::new(
            self.entry(account, r.generation)?
                .get_password()
                .map_err(error)?,
        )
    }
    fn prune(&self, account: &str, keep: Option<u64>) -> Result<()> {
        let entry = self.entry(account, 1)?;
        if keep != Some(1) {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => (),
                Err(e) => return Err(error(e)),
            }
        }
        Ok(())
    }
}
