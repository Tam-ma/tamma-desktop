//! This computer's credential store: macOS Keychain, Windows Credential Manager, or the Linux
//! Secret Service (through the `keyring` crate).
//!
//! Reference syntax: `<service>/<account>`. Tamma writes its own entries under
//! [`TAMMA_SERVICE`] with the account `<scope>:<key>`; a reference may also name an entry the
//! user created themselves (read only — Tamma never deletes it).

use std::fmt;
use std::sync::{Arc, OnceLock};

use crate::{ProviderStatus, Result, SecretError, SecretProvider, SecretValue};

/// Service name for entries Tamma creates.
pub const TAMMA_SERVICE: &str = "app.tamma.desktop.secrets";
/// Every service Tamma itself has ever written starts with this (e.g. the Fast decisions key's
/// `app.tamma.desktop.jev`). Only such entries may be deleted by Tamma.
pub const TAMMA_SERVICE_PREFIX: &str = "app.tamma.desktop";

/// Provider id recorded in references.
pub const ID: &str = "os_keychain";

/// A credential store backend. `get` returns `Ok(None)` for a missing entry.
pub trait KeychainBackend: Send + Sync + fmt::Debug {
    fn available(&self) -> bool;
    fn get(&self, service: &str, account: &str) -> Result<Option<SecretValue>>;
    fn set(&self, service: &str, account: &str, value: &SecretValue) -> Result<()>;
    fn delete(&self, service: &str, account: &str) -> Result<()>;
}

/// Splits `<service>/<account>`; `None` when the syntax is wrong.
pub fn parse_reference(reference: &str) -> Option<(&str, &str)> {
    let (service, account) = reference.split_once('/')?;
    let service_ok = !service.is_empty()
        && service.len() <= 128
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    let account_ok =
        !account.is_empty() && account.len() <= 256 && !account.chars().any(char::is_control);
    (service_ok && account_ok).then_some((service, account))
}

/// The reference for an entry, as `<service>/<account>`.
pub fn reference_for(service: &str, account: &str) -> String {
    format!("{service}/{account}")
}

/// Secret provider over a [`KeychainBackend`].
#[derive(Debug)]
pub struct KeychainProvider {
    backend: Arc<dyn KeychainBackend>,
    scope: String,
}

impl KeychainProvider {
    pub fn new(backend: Arc<dyn KeychainBackend>, scope: impl Into<String>) -> Self {
        Self {
            backend,
            scope: scope.into(),
        }
    }

    /// This computer's credential store. In test builds (`test-fixtures`) it is a process-wide
    /// in-memory store instead: tests never touch the real keychain, not even to read it.
    pub fn system(scope: &str) -> Self {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            Self::new(test_keychain(), scope)
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            Self::new(Arc::new(OsKeychain::default()), scope)
        }
    }

    fn account_for(&self, key: &str) -> Result<String> {
        let ok = !key.is_empty()
            && key.len() <= 160
            && key.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'@')
            });
        if !ok {
            return Err(SecretError::invalid("invalid secret key"));
        }
        Ok(format!("{}:{key}", self.scope))
    }

    fn parse<'a>(&self, reference: &'a str) -> Result<(&'a str, &'a str)> {
        parse_reference(reference)
            .ok_or_else(|| SecretError::invalid("a keychain reference looks like service/account"))
    }
}

impl SecretProvider for KeychainProvider {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "This computer's keychain"
    }
    fn reference_hint(&self) -> &'static str {
        "service/account"
    }
    fn is_reference(&self, reference: &str) -> bool {
        parse_reference(reference).is_some()
    }
    fn status(&self) -> ProviderStatus {
        if self.backend.available() {
            ProviderStatus::Ready
        } else {
            ProviderStatus::Unavailable
        }
    }
    fn resolve(&self, reference: &str) -> Result<SecretValue> {
        let (service, account) = self.parse(reference)?;
        self.backend
            .get(service, account)?
            .ok_or_else(|| SecretError::not_found("no saved secret under that keychain entry"))
    }
    fn writable(&self) -> bool {
        true
    }
    fn store(&self, key: &str, value: &SecretValue) -> Result<String> {
        let account = self.account_for(key)?;
        self.backend.set(TAMMA_SERVICE, &account, value)?;
        Ok(reference_for(TAMMA_SERVICE, &account))
    }
    fn reference_for_key(&self, key: &str) -> Result<String> {
        Ok(reference_for(TAMMA_SERVICE, &self.account_for(key)?))
    }
    /// Only entries Tamma created for this state folder: a Tamma service and an account that
    /// starts with this folder's scope (entries of another `TAMMA_HOME` are not ours to delete).
    fn owns(&self, reference: &str) -> bool {
        parse_reference(reference).is_some_and(|(service, account)| {
            (service == TAMMA_SERVICE_PREFIX
                || service.starts_with(&format!("{TAMMA_SERVICE_PREFIX}.")))
                && !self.scope.is_empty()
                && account.starts_with(&self.scope)
        })
    }
    fn delete(&self, reference: &str) -> Result<()> {
        let (service, account) = self.parse(reference)?;
        if !self.owns(reference) {
            return Err(SecretError::unsupported(
                "Tamma only deletes keychain entries it created",
            ));
        }
        self.backend.delete(service, account)
    }
}

/// The OS store through `keyring`. Errors never include the value.
#[derive(Debug, Default)]
pub struct OsKeychain {
    probed: OnceLock<bool>,
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod os {
    use super::*;

    pub(super) fn map(e: keyring::Error) -> SecretError {
        match e {
            keyring::Error::NoEntry => SecretError::not_found("no saved secret"),
            keyring::Error::BadEncoding(_) => {
                SecretError::invalid("the saved secret is not valid text")
            }
            keyring::Error::TooLong(..) | keyring::Error::Invalid(..) => {
                SecretError::invalid("the keychain entry name is not valid")
            }
            _ => SecretError::unavailable("this computer's credential store is not available"),
        }
    }

    pub(super) fn entry(service: &str, account: &str) -> Result<keyring::Entry> {
        forbid_in_tests();
        keyring::Entry::new(service, account).map_err(map)
    }

    impl KeychainBackend for OsKeychain {
        fn available(&self) -> bool {
            *self.probed.get_or_init(|| {
                // A missing probe entry proves the store answers; anything else means it cannot.
                match entry(TAMMA_SERVICE, "availability-probe")
                    .and_then(|e| e.get_password().map(|_| ()).map_err(map))
                {
                    Ok(()) => true,
                    Err(e) => e.kind == crate::SecretErrorKind::NotFound,
                }
            })
        }
        fn get(&self, service: &str, account: &str) -> Result<Option<SecretValue>> {
            match entry(service, account)?.get_password() {
                Ok(v) => SecretValue::new(v).map(Some),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(map(e)),
            }
        }
        fn set(&self, service: &str, account: &str, value: &SecretValue) -> Result<()> {
            entry(service, account)?
                .set_password(value.expose())
                .map_err(map)
        }
        fn delete(&self, service: &str, account: &str) -> Result<()> {
            match entry(service, account)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(map(e)),
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
impl KeychainBackend for OsKeychain {
    fn available(&self) -> bool {
        let _ = &self.probed;
        false
    }
    fn get(&self, _: &str, _: &str) -> Result<Option<SecretValue>> {
        Err(SecretError::unavailable(
            "this computer's credential store is not available",
        ))
    }
    fn set(&self, _: &str, _: &str, _: &SecretValue) -> Result<()> {
        Err(SecretError::unavailable(
            "this computer's credential store is not available",
        ))
    }
    fn delete(&self, _: &str, _: &str) -> Result<()> {
        Err(SecretError::unavailable(
            "this computer's credential store is not available",
        ))
    }
}

/// Whether this build swaps the OS keychain for an in-memory store (test builds).
pub const fn os_keychain_is_mocked() -> bool {
    cfg!(any(test, feature = "test-fixtures"))
}

/// Test builds must never reach this computer's keychain.
#[allow(dead_code)]
fn forbid_in_tests() {
    #[cfg(any(test, feature = "test-fixtures"))]
    panic!("a test reached this computer's keychain; use an in-memory store");
}

/// The process-wide in-memory keychain used by test builds.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn test_keychain() -> Arc<MemoryKeychain> {
    static SHARED: OnceLock<Arc<MemoryKeychain>> = OnceLock::new();
    SHARED.get_or_init(Default::default).clone()
}

/// Deterministic in-memory store for tests, with a switch to simulate a locked store.
#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Debug)]
pub struct MemoryKeychain {
    entries: std::sync::Mutex<std::collections::BTreeMap<(String, String), SecretValue>>,
    available: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl Default for MemoryKeychain {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            available: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
impl MemoryKeychain {
    pub fn set_available(&self, available: bool) {
        self.available
            .store(available, std::sync::atomic::Ordering::SeqCst);
    }
    /// Seeds an entry (e.g. a pre-existing legacy item).
    pub fn insert(&self, service: &str, account: &str, value: &str) {
        self.lock().insert(
            (service.into(), account.into()),
            SecretValue::new(value).expect("valid test secret"),
        );
    }
    pub fn contains(&self, service: &str, account: &str) -> bool {
        self.lock()
            .contains_key(&(service.to_owned(), account.to_owned()))
    }
    pub fn len(&self) -> usize {
        self.lock().len()
    }
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
    fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::BTreeMap<(String, String), SecretValue>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn check(&self) -> Result<()> {
        if self.available.load(std::sync::atomic::Ordering::SeqCst) {
            Ok(())
        } else {
            Err(SecretError::unavailable(
                "this computer's credential store is locked",
            ))
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
impl KeychainBackend for MemoryKeychain {
    fn available(&self) -> bool {
        self.check().is_ok()
    }
    fn get(&self, service: &str, account: &str) -> Result<Option<SecretValue>> {
        self.check()?;
        Ok(self
            .lock()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned())
    }
    fn set(&self, service: &str, account: &str, value: &SecretValue) -> Result<()> {
        self.check()?;
        self.lock()
            .insert((service.into(), account.into()), value.clone());
        Ok(())
    }
    fn delete(&self, service: &str, account: &str) -> Result<()> {
        self.check()?;
        self.lock()
            .remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_syntax() {
        assert_eq!(
            parse_reference("app.tamma.desktop.jev/abc"),
            Some(("app.tamma.desktop.jev", "abc"))
        );
        assert_eq!(
            parse_reference("svc/acct/with/slash"),
            Some(("svc", "acct/with/slash"))
        );
        assert!(parse_reference("noslash").is_none());
        assert!(parse_reference("/acct").is_none());
        assert!(parse_reference("svc/").is_none());
        assert!(parse_reference("bad service/a").is_none());
        assert!(parse_reference("svc/a\tb").is_none());
    }

    #[test]
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    #[should_panic(expected = "a test reached this computer's keychain")]
    fn touching_the_os_keychain_in_a_test_panics() {
        let _ = OsKeychain::default().get("app.tamma.desktop.secrets", "x");
    }

    #[test]
    fn system_is_in_memory_in_tests() {
        assert!(os_keychain_is_mocked());
        let p = KeychainProvider::system("s");
        assert_eq!(p.status(), ProviderStatus::Ready);
        let r = p
            .store("k", &SecretValue::new("mem-value-123").unwrap())
            .unwrap();
        assert_eq!(p.resolve(&r).unwrap().expose(), "mem-value-123");
    }

    #[test]
    fn writes_are_scoped_and_owned() {
        let mem = Arc::new(MemoryKeychain::default());
        let a = KeychainProvider::new(mem.clone(), "scope-a");
        let b = KeychainProvider::new(mem.clone(), "scope-b");
        let v = SecretValue::new("value-a").unwrap();
        let ra = a.store("k", &v).unwrap();
        let rb = b.store("k", &SecretValue::new("value-b").unwrap()).unwrap();
        assert_ne!(ra, rb);
        assert_eq!(a.resolve(&ra).unwrap().expose(), "value-a");
        assert!(a.owns(&ra));
        assert!(a.owns("app.tamma.desktop.jev/scope-a-legacy"));
        assert!(
            !a.owns("app.tamma.desktop.jev/x"),
            "another state folder's entry"
        );
        assert!(!a.owns(&rb), "scope-b entries are not scope-a's");
        assert!(!a.owns("app.tamma.desktopper/x"));
        assert!(!a.owns("com.example/x"));
        assert!(a.delete("com.example/x").is_err());
        assert!(a.store("bad key", &v).is_err());
        a.delete(&ra).unwrap();
        a.delete(&ra).unwrap();
        assert_eq!(mem.len(), 1);
    }
}
