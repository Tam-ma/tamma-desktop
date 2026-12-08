//! Secret references and secret providers.
//!
//! Settings, connector accounts and provider accounts never hold a secret. They hold a
//! [`SecretReference`] — `{provider, reference}` — that names a secret kept by a
//! [`SecretProvider`]: the OS credential store ([`keychain::KeychainProvider`]) or 1Password
//! ([`onepassword::OnePasswordProvider`], read-only through the `op` CLI). A value is read only
//! when it is about to be used, kept in memory as a [`SecretValue`] (zeroized on drop, redacted in
//! `Debug`, not `Serialize`), and never logged.
//!
//! Adapted from T3 Code's secret provider packages (`packages/contracts/src/secretReference.ts`,
//! `packages/secret-provider-core`, `packages/secret-provider-definitions`,
//! `packages/secret-provider-onepassword`), rewritten for Tamma in Rust.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub mod guard;
pub mod keychain;
pub mod onepassword;

/// Longest provider id (`os_keychain`, `one_password`, …).
pub const MAX_PROVIDER_ID: usize = 64;
/// Longest provider-specific reference.
pub const MAX_REFERENCE: usize = 1024;
/// Largest secret value accepted from a provider or the user.
pub const MAX_SECRET_BYTES: usize = 64 * 1024;

/// What went wrong, without ever carrying the secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretErrorKind {
    /// A malformed reference or value.
    Invalid,
    /// The provider answered, but holds nothing under that reference.
    NotFound,
    /// The provider is not installed, signed out, locked or did not answer.
    Unavailable,
    /// The provider cannot do this (1Password is read-only here).
    Unsupported,
}

/// A secret-layer error. Messages are plain and never include a secret value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SecretError {
    pub kind: SecretErrorKind,
    pub message: String,
}

impl SecretError {
    pub fn new(kind: SecretErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(SecretErrorKind::Invalid, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(SecretErrorKind::NotFound, message)
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(SecretErrorKind::Unavailable, message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(SecretErrorKind::Unsupported, message)
    }
}

pub type Result<T> = std::result::Result<T, SecretError>;

/// Points at a secret held by a secret provider. The secret itself is never stored here.
///
/// Wire shape: `{"provider": "one_password", "reference": "op://vault/item/field"}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretReference {
    pub provider: String,
    pub reference: String,
}

impl SecretReference {
    pub fn new(provider: impl Into<String>, reference: impl Into<String>) -> Result<Self> {
        let r = Self {
            provider: provider.into(),
            reference: reference.into(),
        };
        r.validate()?;
        Ok(r)
    }

    /// Shape checks every provider shares; provider-specific syntax is the provider's to check.
    pub fn validate(&self) -> Result<()> {
        let p = &self.provider;
        let provider_ok = !p.is_empty()
            && p.len() <= MAX_PROVIDER_ID
            && p.as_bytes()[0].is_ascii_alphanumeric()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !provider_ok {
            return Err(SecretError::invalid("unknown secret provider"));
        }
        let r = &self.reference;
        if r.trim().is_empty()
            || r.trim() != r
            || r.len() > MAX_REFERENCE
            || r.chars().any(char::is_control)
        {
            return Err(SecretError::invalid(
                "a secret reference must be one line of at most 1024 characters",
            ));
        }
        Ok(())
    }
}

/// A secret value in memory. Zeroized on drop, redacted in `Debug`, never serialized.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(Zeroizing<String>);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = Zeroizing::new(value.into());
        if value.trim().is_empty() {
            return Err(SecretError::invalid("the secret is empty"));
        }
        if value.len() > MAX_SECRET_BYTES {
            return Err(SecretError::invalid("the secret is too long"));
        }
        if value.contains('\0') {
            return Err(SecretError::invalid("the secret contains a NUL character"));
        }
        guard::remember(&value);
        Ok(Self(value))
    }

    /// The raw value — only at the point of use (an outbound header, a child's environment).
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The last four characters, only when the value is long enough that they reveal little.
    pub fn last4(&self) -> Option<String> {
        let chars: Vec<char> = self.0.chars().collect();
        if chars.len() < 12 {
            return None;
        }
        Some(chars[chars.len() - 4..].iter().collect())
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// A credential field that accepts either a plain value or a reference.
///
/// Plain values entered in the app are stored through a provider and replaced by a reference
/// before anything is persisted (see [`SecretRegistry::store`]).
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum SecretInput {
    Reference(SecretReference),
    Plain(String),
}

impl fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretInput::Reference(r) => f.debug_tuple("Reference").field(r).finish(),
            SecretInput::Plain(_) => f.write_str("Plain(<redacted>)"),
        }
    }
}

/// Whether a provider can be used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    Ready,
    NotInstalled,
    SignedOut,
    Unavailable,
}

/// One kind of secret provider.
pub trait SecretProvider: Send + Sync + fmt::Debug {
    /// Stable id recorded in references (`os_keychain`, `one_password`).
    fn id(&self) -> &'static str;
    /// Plain name shown in the app.
    fn label(&self) -> &'static str;
    /// Example of the reference syntax, shown as a placeholder.
    fn reference_hint(&self) -> &'static str;
    /// Whether `reference` is syntax this provider can read.
    fn is_reference(&self, reference: &str) -> bool;
    /// Whether the provider can be used now. May run a quick probe.
    fn status(&self) -> ProviderStatus;
    /// Reads the secret `reference` names.
    fn resolve(&self, reference: &str) -> Result<SecretValue>;
    /// Whether Tamma may write new secrets here.
    fn writable(&self) -> bool {
        false
    }
    /// Stores `value` under Tamma's own `key`, returning the reference that reads it back.
    fn store(&self, _key: &str, _value: &SecretValue) -> Result<String> {
        Err(SecretError::unsupported(format!(
            "{} is read-only in Tamma",
            self.label()
        )))
    }
    /// The reference [`SecretProvider::store`] returns for `key`, without storing anything.
    fn reference_for_key(&self, _key: &str) -> Result<String> {
        Err(SecretError::unsupported(format!(
            "{} is read-only in Tamma",
            self.label()
        )))
    }
    /// Whether `reference` names an entry Tamma created (and may therefore delete).
    fn owns(&self, _reference: &str) -> bool {
        false
    }
    /// Deletes an entry Tamma created. Missing entries are not an error.
    fn delete(&self, _reference: &str) -> Result<()> {
        Err(SecretError::unsupported(format!(
            "{} is read-only in Tamma",
            self.label()
        )))
    }
}

/// What the app shows about one provider. Carries no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub status: ProviderStatus,
    pub writable: bool,
    pub reference_hint: &'static str,
}

/// The set of configured providers.
#[derive(Debug, Clone)]
pub struct SecretRegistry {
    providers: Vec<Arc<dyn SecretProvider>>,
}

impl SecretRegistry {
    /// Fails when two providers share an id.
    pub fn new(providers: Vec<Arc<dyn SecretProvider>>) -> Result<Self> {
        for (i, p) in providers.iter().enumerate() {
            if providers[..i].iter().any(|q| q.id() == p.id()) {
                return Err(SecretError::invalid(format!(
                    "secret provider `{}` is defined more than once",
                    p.id()
                )));
            }
        }
        Ok(Self { providers })
    }

    /// No providers (nothing resolves, nothing is stored).
    pub fn empty() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    pub fn find(&self, id: &str) -> Option<&Arc<dyn SecretProvider>> {
        self.providers.iter().find(|p| p.id() == id)
    }

    fn provider_for(&self, r: &SecretReference) -> Result<&Arc<dyn SecretProvider>> {
        r.validate()?;
        let p = self
            .find(&r.provider)
            .ok_or_else(|| SecretError::invalid("unknown secret provider"))?;
        if !p.is_reference(&r.reference) {
            return Err(SecretError::invalid(format!(
                "that is not a {} reference (example: {})",
                p.label(),
                p.reference_hint()
            )));
        }
        Ok(p)
    }

    /// Checks that `r` names a known provider and uses its syntax. Reads nothing.
    pub fn validate(&self, r: &SecretReference) -> Result<()> {
        self.provider_for(r).map(|_| ())
    }

    /// Reads the secret `r` names.
    pub fn resolve(&self, r: &SecretReference) -> Result<SecretValue> {
        self.provider_for(r)?.resolve(&r.reference)
    }

    /// Checks a reference a person or caller supplied: Tamma's own keychain entries (connector
    /// tokens, account keys, the Fast decisions key …) can never be pointed at from outside.
    pub fn validate_user_reference(&self, r: &SecretReference) -> Result<()> {
        self.validate(r)?;
        let tamma_entry = r.provider == keychain::ID
            && keychain::parse_reference(&r.reference)
                .is_some_and(|(service, _)| keychain::is_tamma_service(service));
        if tamma_entry {
            return Err(SecretError::invalid(
                "choose your own keychain item or a 1Password item; Tamma's own saved secrets can't be used here",
            ));
        }
        Ok(())
    }

    /// Reads a reference a person or caller supplied (see [`Self::validate_user_reference`]).
    pub fn resolve_user_reference(&self, r: &SecretReference) -> Result<SecretValue> {
        self.validate_user_reference(r)?;
        self.resolve(r)
    }

    /// Resolves a plain-or-reference input without storing anything.
    pub fn resolve_input(&self, input: &SecretInput) -> Result<SecretValue> {
        match input {
            SecretInput::Reference(r) => self.resolve_user_reference(r),
            SecretInput::Plain(v) => SecretValue::new(v.clone()),
        }
    }

    /// The writable provider new secrets go to, when one is ready.
    pub fn default_store(&self) -> Option<&Arc<dyn SecretProvider>> {
        self.providers
            .iter()
            .find(|p| p.writable() && p.status() == ProviderStatus::Ready)
    }

    /// Stores `value` under Tamma's `key` in the default writable provider and verifies that it
    /// reads back unchanged before returning its reference.
    pub fn store(&self, key: &str, value: &SecretValue) -> Result<SecretReference> {
        let p = self.default_store().ok_or_else(|| {
            SecretError::unavailable("this computer's credential store is not available")
        })?;
        let reference = SecretReference::new(p.id(), p.store(key, value)?)?;
        let back = p.resolve(&reference.reference)?;
        if back.expose() != value.expose() {
            return Err(SecretError::unavailable(
                "the credential store did not keep the secret",
            ));
        }
        Ok(reference)
    }

    /// The reference `key` has (or would have) in the default writable provider.
    pub fn stored_reference(&self, key: &str) -> Result<SecretReference> {
        let p = self.default_store().ok_or_else(|| {
            SecretError::unavailable("this computer's credential store is not available")
        })?;
        SecretReference::new(p.id(), p.reference_for_key(key)?)
    }

    /// Whether `r` names an entry Tamma created.
    pub fn owns(&self, r: &SecretReference) -> bool {
        self.provider_for(r).is_ok_and(|p| p.owns(&r.reference))
    }

    /// Deletes `r` only when Tamma created it; a reference the user pointed at is left alone.
    pub fn delete_owned(&self, r: &SecretReference) -> Result<bool> {
        let p = self.provider_for(r)?;
        if !p.owns(&r.reference) {
            return Ok(false);
        }
        p.delete(&r.reference)?;
        Ok(true)
    }

    /// Provider list for the app.
    pub fn describe(&self) -> Vec<ProviderInfo> {
        self.providers
            .iter()
            .map(|p| ProviderInfo {
                id: p.id(),
                label: p.label(),
                status: p.status(),
                writable: p.writable(),
                reference_hint: p.reference_hint(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keychain::{KeychainProvider, MemoryKeychain};

    fn registry() -> (SecretRegistry, Arc<MemoryKeychain>) {
        let mem = Arc::new(MemoryKeychain::default());
        let kc = KeychainProvider::new(mem.clone(), "test-scope");
        (SecretRegistry::new(vec![Arc::new(kc)]).unwrap(), mem)
    }

    #[test]
    fn reference_shape() {
        assert!(SecretReference::new("one_password", "op://v/i/f").is_ok());
        assert!(SecretReference::new("", "x").is_err());
        assert!(SecretReference::new("-x", "x").is_err());
        assert!(SecretReference::new("a b", "x").is_err());
        assert!(SecretReference::new("p", " x").is_err());
        assert!(SecretReference::new("p", "a\nb").is_err());
        assert!(SecretReference::new("p", "x".repeat(1025)).is_err());
        let parsed: SecretReference =
            serde_json::from_str(r#"{"provider":"os_keychain","reference":"s/a"}"#).unwrap();
        assert_eq!(parsed.provider, "os_keychain");
        assert!(serde_json::from_str::<SecretReference>(
            r#"{"provider":"p","reference":"r","value":"x"}"#
        )
        .is_err());
    }

    #[test]
    fn value_is_redacted_and_validated() {
        let v = SecretValue::new("marker-value-0001").unwrap();
        assert!(!format!("{v:?}").contains("marker"));
        assert_eq!(v.last4().as_deref(), Some("0001"));
        assert_eq!(SecretValue::new("short").unwrap().last4(), None);
        assert!(SecretValue::new("  ").is_err());
        assert!(SecretValue::new("a\0b").is_err());
        let input: SecretInput = serde_json::from_str(r#""marker-plain""#).unwrap();
        assert!(!format!("{input:?}").contains("marker"));
        let input: SecretInput =
            serde_json::from_str(r#"{"provider":"os_keychain","reference":"s/a"}"#).unwrap();
        assert!(matches!(input, SecretInput::Reference(_)));
    }

    #[test]
    fn duplicate_providers_are_refused() {
        let mem = Arc::new(MemoryKeychain::default());
        let a: Arc<dyn SecretProvider> = Arc::new(KeychainProvider::new(mem.clone(), "a"));
        let b: Arc<dyn SecretProvider> = Arc::new(KeychainProvider::new(mem, "b"));
        assert!(SecretRegistry::new(vec![a, b]).is_err());
    }

    #[test]
    fn store_verifies_and_owned_delete_only() {
        let (reg, mem) = registry();
        let v = SecretValue::new("stored-secret-1234").unwrap();
        let r = reg.store("connector.gh.1", &v).unwrap();
        assert_eq!(r.provider, "os_keychain");
        assert!(!r.reference.contains("stored-secret"));
        assert_eq!(reg.resolve(&r).unwrap().expose(), "stored-secret-1234");
        assert!(reg.owns(&r));
        // A user's own keychain item is read, never deleted.
        mem.insert("com.example.cli", "me", "user-item-value");
        let user = SecretReference::new("os_keychain", "com.example.cli/me").unwrap();
        assert_eq!(reg.resolve(&user).unwrap().expose(), "user-item-value");
        assert!(!reg.delete_owned(&user).unwrap());
        assert!(reg.resolve(&user).is_ok());
        assert!(reg.delete_owned(&r).unwrap());
        assert_eq!(reg.resolve(&r).unwrap_err().kind, SecretErrorKind::NotFound);
        // Unknown provider and wrong syntax are refused before any read.
        assert!(reg
            .resolve(&SecretReference::new("vault9", "x").unwrap())
            .is_err());
        assert!(reg
            .validate(&SecretReference::new("os_keychain", "no-slash").unwrap())
            .is_err());
    }

    #[test]
    fn tamma_entries_cannot_be_named_in_another_case() {
        let (reg, mem) = registry();
        mem.insert("app.tamma.desktop.secrets", "a:k", "tamma-owned-value-77");
        // Windows Credential Manager matches names without case: every spelling is Tamma's.
        for service in [
            "app.tamma.desktop.secrets",
            "APP.TAMMA.DESKTOP.SECRETS",
            "App.Tamma.Desktop.Jev",
            "APP.TAMMA.DESKTOP",
        ] {
            let r = SecretReference::new("os_keychain", format!("{service}/a:k")).unwrap();
            assert!(reg.validate_user_reference(&r).is_err(), "{service}");
            assert!(reg.resolve_user_reference(&r).is_err(), "{service}");
        }
        // A name that only starts the same way is the person's.
        let other = SecretReference::new("os_keychain", "app.tamma.desktopper/x").unwrap();
        assert!(reg.validate_user_reference(&other).is_ok());
    }

    #[test]
    fn store_fails_closed_without_a_ready_store() {
        let (reg, mem) = registry();
        mem.set_available(false);
        let err = reg
            .store("k", &SecretValue::new("value-xyz").unwrap())
            .unwrap_err();
        assert_eq!(err.kind, SecretErrorKind::Unavailable);
    }
}
