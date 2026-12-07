//! The OS credential store behind Tamma's secrets: the Fast-decisions (Jev) key and provider
//! accounts' secret variables. On macOS, the login keychain through the Security framework
//! ([`crate::keychain_acl`]: saving over an item other programs can read replaces it, and reads
//! wait for the start-up access check). Elsewhere, Windows Credential Manager or the Secret
//! Service through `keyring`. Never the `security` command-line tool, and never in a test
//! binary ([`tamma_core::os_keychain::forbid_in_tests`]). Errors never carry a value.

use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreError {
    /// The value is too long for this store (Windows Credential Manager; the macOS keychain
    /// has no such small limit).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    TooLong,
    /// The store can't be used (locked, missing, refused).
    Unavailable,
}

/// Reads a value; `None` when there is none.
pub(crate) fn get(service: &str, account: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
    #[cfg(not(test))]
    tamma_core::os_keychain::forbid_in_tests(service);
    imp::get(service, account)
}

/// Saves (or overwrites) a value.
pub(crate) fn set(service: &str, account: &str, value: &str) -> Result<(), StoreError> {
    #[cfg(not(test))]
    tamma_core::os_keychain::forbid_in_tests(service);
    imp::set(service, account, value)
}

/// Deletes a value. A missing one is fine.
pub(crate) fn delete(service: &str, account: &str) -> Result<(), StoreError> {
    #[cfg(not(test))]
    tamma_core::os_keychain::forbid_in_tests(service);
    imp::delete(service, account)
}

#[cfg(all(not(test), target_os = "macos"))]
mod imp {
    use super::StoreError;
    use crate::keychain_acl as acl;
    use zeroize::Zeroizing;

    /// The login keychain, once the start-up check is done (at most [`acl::WAIT_LIMIT`]; a
    /// read during shutdown gives up at once).
    fn keychain() -> Result<security_framework::os::macos::keychain::SecKeychain, StoreError> {
        acl::wait_ready(acl::WAIT_LIMIT).map_err(|_| StoreError::Unavailable)?;
        acl::login().map_err(|_| StoreError::Unavailable)
    }

    pub(super) fn get(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, StoreError> {
        let Some(bytes) =
            acl::get(&keychain()?, service, account).map_err(|_| StoreError::Unavailable)?
        else {
            return Ok(None);
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| StoreError::Unavailable)?;
        Ok(Some(Zeroizing::new(text.to_owned())))
    }

    pub(super) fn set(service: &str, account: &str, value: &str) -> Result<(), StoreError> {
        let own = acl::own_identity();
        acl::save(&keychain()?, service, account, value.as_bytes(), &own)
            .map_err(|_| StoreError::Unavailable)
    }

    pub(super) fn delete(service: &str, account: &str) -> Result<(), StoreError> {
        acl::delete(&keychain()?, service, account).map_err(|_| StoreError::Unavailable)
    }
}

#[cfg(all(not(test), not(target_os = "macos")))]
mod imp {
    use super::StoreError;
    use zeroize::Zeroizing;

    fn entry(service: &str, account: &str) -> Result<keyring::Entry, StoreError> {
        keyring::Entry::new(service, account).map_err(|_| StoreError::Unavailable)
    }

    fn error(e: keyring::Error) -> StoreError {
        match e {
            keyring::Error::TooLong(..) => StoreError::TooLong,
            _ => StoreError::Unavailable,
        }
    }

    pub(super) fn get(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, StoreError> {
        match entry(service, account)?.get_password() {
            Ok(value) => Ok(Some(Zeroizing::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(error(e)),
        }
    }

    pub(super) fn set(service: &str, account: &str, value: &str) -> Result<(), StoreError> {
        entry(service, account)?.set_password(value).map_err(error)
    }

    pub(super) fn delete(service: &str, account: &str) -> Result<(), StoreError> {
        match entry(service, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(error(e)),
        }
    }
}

#[cfg(test)]
#[path = "os_store/tests/memory.rs"]
pub(crate) mod memory;
#[cfg(test)]
use memory as imp;

#[cfg(test)]
#[path = "os_store/tests/consumers.rs"]
mod consumers;
