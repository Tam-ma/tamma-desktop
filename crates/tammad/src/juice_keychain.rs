//! Where the Juice sign-in is kept: one item in the OS credential store
//! ([`crate::os_store`]), scoped to this daemon's state root. Never a file.
use tamma_connectors::{
    juice::VAULT_ACCOUNT,
    vault::{Secret, SecretRef, SecretVault},
    ConnectorError, Result,
};
use tamma_core::ErrorCode;

/// The credential store service of the Juice sign-in; the account is the state-root scope.
pub(crate) const SERVICE: &str = "app.tamma.desktop.juice";
const BACKEND: &str = "os-keychain";

/// The single Juice slot. `0` is the state-root scope.
#[derive(Debug)]
pub(crate) struct JuiceKeychain(pub String);

impl JuiceKeychain {
    pub(crate) fn for_state_root(root: &std::path::Path) -> Self {
        use sha2::{Digest, Sha256};
        JuiceKeychain(hex::encode(Sha256::digest(
            root.as_os_str().as_encoded_bytes(),
        )))
    }
}

/// Only the one Juice slot exists in this vault.
pub(crate) fn check(account: &str, generation: u64) -> Result<()> {
    if account != VAULT_ACCOUNT || generation != 1 {
        return Err(ConnectorError::invalid(
            "invalid Juice credential reference",
        ));
    }
    Ok(())
}

/// Whether `reference` names this vault's slot for `account`.
pub(crate) fn check_reference(account: &str, reference: &SecretRef) -> Result<()> {
    if reference.backend != BACKEND || reference.account_id != account {
        return Err(ConnectorError::invalid("Juice credential scope mismatch"));
    }
    check(account, reference.generation)
}

fn unavailable(_: crate::os_store::StoreError) -> ConnectorError {
    ConnectorError::new(ErrorCode::Internal, "OS credential store unavailable")
}

impl SecretVault for JuiceKeychain {
    fn backend(&self) -> &'static str {
        BACKEND
    }
    fn stage(&self, account: &str, generation: u64, secret: &Secret) -> Result<SecretRef> {
        check(account, generation)?;
        crate::os_store::set(SERVICE, &self.0, secret.expose()).map_err(unavailable)?;
        Ok(SecretRef {
            backend: BACKEND.into(),
            account_id: account.into(),
            generation,
        })
    }
    fn resolve(&self, account: &str, reference: &SecretRef) -> Result<Secret> {
        check_reference(account, reference)?;
        match crate::os_store::get(SERVICE, &self.0).map_err(unavailable)? {
            Some(value) => Secret::new(value.as_str()),
            None => Err(ConnectorError::new(
                ErrorCode::NotFound,
                "no Juice sign-in is stored",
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
mod tests {
    use super::*;

    fn reference(backend: &str, account: &str, generation: u64) -> SecretRef {
        SecretRef {
            backend: backend.into(),
            account_id: account.into(),
            generation,
        }
    }

    #[test]
    fn only_the_one_juice_slot_is_accepted() {
        assert!(check(VAULT_ACCOUNT, 1).is_ok());
        for (account, generation) in [("jev", 1), (VAULT_ACCOUNT, 2), ("", 1), (VAULT_ACCOUNT, 0)] {
            let error = check(account, generation).unwrap_err();
            assert_eq!(
                error.code,
                ErrorCode::InvalidParams,
                "{account} {generation}"
            );
        }
        assert!(check_reference(VAULT_ACCOUNT, &reference(BACKEND, VAULT_ACCOUNT, 1)).is_ok());
        for bad in [
            reference("memory", VAULT_ACCOUNT, 1),
            reference(BACKEND, "jev", 1),
            reference(BACKEND, VAULT_ACCOUNT, 2),
        ] {
            assert!(check_reference(VAULT_ACCOUNT, &bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_wrong_reference_is_refused_before_the_credential_store_is_touched() {
        // A test binary must never reach the real store: these all return before it.
        let vault = JuiceKeychain("scope".into());
        assert_eq!(vault.backend(), "os-keychain");
        let secret = Secret::new("value").unwrap();
        assert!(vault.stage("other", 1, &secret).is_err());
        assert!(vault.stage(VAULT_ACCOUNT, 2, &secret).is_err());
        assert!(vault
            .resolve(VAULT_ACCOUNT, &reference("memory", VAULT_ACCOUNT, 1))
            .is_err());
        assert!(vault.prune("other", None).is_err());
        // Keeping the one slot deletes nothing.
        assert!(vault.prune(VAULT_ACCOUNT, Some(1)).is_ok());
        assert_eq!(
            unavailable(crate::os_store::StoreError::Unavailable).code,
            ErrorCode::Internal
        );
    }

    #[test]
    fn the_slot_is_scoped_to_the_state_root() {
        let a = JuiceKeychain::for_state_root(std::path::Path::new("/tmp/one"));
        let b = JuiceKeychain::for_state_root(std::path::Path::new("/tmp/two"));
        assert_ne!(a.0, b.0);
        assert_eq!(a.0.len(), 64);
        assert_eq!(
            a.0,
            JuiceKeychain::for_state_root(std::path::Path::new("/tmp/one")).0
        );
        assert!(!format!("{a:?}").contains("/tmp/one"));
    }
}
