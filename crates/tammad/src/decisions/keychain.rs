//! Dedicated single-slot vaults in the OS credential store ([`crate::os_store`]), scoped to one
//! daemon state root: the Fast-decisions (Jev) key and the Saqr root key.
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
    /// The Fast-decisions (Jev) key of the state root `scope`.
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

#[cfg(test)]
#[path = "keychain/tests/slot.rs"]
mod tests;
