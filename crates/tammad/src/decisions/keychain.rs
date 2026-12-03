//! Dedicated single-slot connector vault, scoped to one daemon state root.
use tamma_connectors::{
    vault::{Secret, SecretRef, SecretVault},
    ConnectorError, Result,
};
use tamma_core::ErrorCode;
/// The keychain service of the Fast-decisions (Jev) key; the account is the state-root scope.
pub(crate) const SERVICE: &str = "app.tamma.desktop.jev";
#[derive(Debug)]
pub(super) struct Keychain(pub String);
impl Keychain {
    fn entry(&self, account: &str, generation: u64) -> Result<keyring::Entry> {
        if account != "jev" || generation != 1 {
            return Err(ConnectorError::invalid(
                "invalid decision credential reference",
            ));
        }
        tamma_core::os_keychain::forbid_in_tests(SERVICE);
        keyring::Entry::new(SERVICE, &self.0).map_err(error)
    }
}
fn error(e: keyring::Error) -> ConnectorError {
    if matches!(e, keyring::Error::NoEntry) {
        ConnectorError::new(ErrorCode::NotFound, "decision key is absent")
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
                "decision credential scope mismatch",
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
