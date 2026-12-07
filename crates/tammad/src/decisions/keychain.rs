//! Dedicated single-slot connector vault, scoped to one daemon state root, in the OS credential
//! store ([`crate::os_store`]).
use tamma_connectors::{
    vault::{Secret, SecretRef, SecretVault},
    ConnectorError, Result,
};
use tamma_core::ErrorCode;
/// The keychain service of the Fast-decisions (Jev) key; the account is the state-root scope.
pub(crate) const SERVICE: &str = "app.tamma.desktop.jev";
#[derive(Debug)]
pub(super) struct Keychain(pub String);
fn check(account: &str, generation: u64) -> Result<()> {
    if account != "jev" || generation != 1 {
        return Err(ConnectorError::invalid(
            "invalid decision credential reference",
        ));
    }
    Ok(())
}
fn unavailable(_: crate::os_store::StoreError) -> ConnectorError {
    ConnectorError::new(ErrorCode::Internal, "OS credential store unavailable")
}
impl SecretVault for Keychain {
    fn backend(&self) -> &'static str {
        "os-keychain"
    }
    fn stage(&self, account: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        check(account, generation)?;
        crate::os_store::set(SERVICE, &self.0, secret.expose()).map_err(unavailable)?;
        Ok(SecretRef {
            backend: self.backend().into(),
            account_id: account.into(),
            generation,
        })
    }
    fn resolve(&self, account: &str, r: &SecretRef) -> Result<Secret> {
        if r.backend != self.backend() || r.account_id != account {
            return Err(ConnectorError::invalid(
                "decision credential scope mismatch",
            ));
        }
        check(account, r.generation)?;
        match crate::os_store::get(SERVICE, &self.0).map_err(unavailable)? {
            Some(value) => Secret::new(value.as_str()),
            None => Err(ConnectorError::new(
                ErrorCode::NotFound,
                "decision key is absent",
            )),
        }
    }
    fn prune(&self, account: &str, keep: Option<u64>) -> Result<()> {
        check(account, 1)?;
        if keep != Some(1) {
            crate::os_store::delete(SERVICE, &self.0).map_err(unavailable)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "keychain/tests/slot.rs"]
mod tests;
