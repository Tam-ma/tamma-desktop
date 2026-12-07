//! An account's own environment variables for its agent, some of them secret (API keys).
//!
//! The registry keeps a secret variable's **name** and the credential generation its value was
//! saved under ([`SecretEnvRef`]); never the value. Values live in the OS keychain behind
//! [`EnvSecretStore`], one entry per account, variable and generation ([`EnvSecretKey`]). They
//! are read only when the account's agent is launched (or its limits are checked), into that
//! one process's environment, and never returned, logged or put in an event.
//!
//! `tammad` plugs in the OS keychain (macOS Keychain, Windows Credential Manager, the Secret
//! Service on Linux). Without one, [`NoKeychain`] refuses to save a secret: values are never
//! written to a plain file instead. [`MemoryEnvSecrets`] is the in-memory store tests use.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::error::HubError;
use crate::launch_env;

/// Most variables (plain and secret together) one account may set.
pub const MAX_ACCOUNT_VARS: usize = 64;
/// Largest plain value.
pub const MAX_PLAIN_VALUE: usize = 4096;
/// Largest secret value.
pub const MAX_SECRET_VALUE: usize = 16 * 1024;
/// Longest variable name.
pub const MAX_NAME: usize = 128;

/// Where one secret variable's value is kept. Carries no secret bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretEnvRef {
    /// The store the value was saved in (`os-keychain`, or `memory` in tests).
    pub backend: String,
    /// The account's credential generation when the value was saved.
    pub generation: u64,
    /// Set when the value is not in Tamma's keychain entry but where the person keeps it
    /// (a 1Password item, or a keychain entry of their own), read through the daemon's secret
    /// providers at launch. Carries no secret bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<tamma_secrets::SecretReference>,
}

/// The address of one saved value: account, variable and generation. Never the value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EnvSecretKey {
    /// The account id, case-folded.
    pub account: String,
    /// The account's random id: a new account under a removed one's name never reads its values.
    pub nonce: String,
    pub var: String,
    pub generation: u64,
}

impl EnvSecretKey {
    /// The keychain entry name.
    pub fn entry_name(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.account, self.nonce, self.var, self.generation
        )
    }
}

/// A place to keep secret values. Implementations never put a value in an error message.
pub trait EnvSecretStore: Send + Sync + std::fmt::Debug {
    /// Name recorded in [`SecretEnvRef::backend`].
    fn backend(&self) -> &'static str;
    /// Saves (or overwrites) one value.
    fn set(&self, key: &EnvSecretKey, value: &str) -> Result<(), HubError>;
    /// Reads one value; `None` when the entry is gone.
    fn get(&self, key: &EnvSecretKey) -> Result<Option<String>, HubError>;
    /// Deletes one value. Deleting a missing entry succeeds.
    fn delete(&self, key: &EnvSecretKey) -> Result<(), HubError>;
}

/// The message when no keychain can be used.
pub fn keychain_unavailable() -> HubError {
    HubError::invalid(
        "Tamma can't reach this computer's keychain, so it can't save secret values. Unlock or set up the system keychain and try again.",
    )
}

/// No keychain on this computer: nothing secret can be saved.
#[derive(Debug, Default)]
pub struct NoKeychain;

impl EnvSecretStore for NoKeychain {
    fn backend(&self) -> &'static str {
        "none"
    }
    fn set(&self, _: &EnvSecretKey, _: &str) -> Result<(), HubError> {
        Err(keychain_unavailable())
    }
    fn get(&self, _: &EnvSecretKey) -> Result<Option<String>, HubError> {
        Err(keychain_unavailable())
    }
    fn delete(&self, _: &EnvSecretKey) -> Result<(), HubError> {
        Ok(())
    }
}

/// In-memory store for tests and simulations. `set_locked(true)` makes every call fail, like a
/// locked keychain.
#[derive(Debug, Default)]
pub struct MemoryEnvSecrets {
    entries: Mutex<BTreeMap<String, String>>,
    locked: std::sync::atomic::AtomicBool,
    reads: std::sync::atomic::AtomicUsize,
}

impl MemoryEnvSecrets {
    pub fn set_locked(&self, locked: bool) {
        self.locked
            .store(locked, std::sync::atomic::Ordering::SeqCst);
    }

    /// Entry names currently saved.
    pub fn entry_names(&self) -> Vec<String> {
        self.lock().keys().cloned().collect()
    }

    /// Whether any saved entry holds `value`.
    pub fn holds_value(&self, value: &str) -> bool {
        self.lock().values().any(|v| v == value)
    }

    /// How many reads reached the store.
    pub fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn check(&self) -> Result<(), HubError> {
        if self.locked.load(std::sync::atomic::Ordering::SeqCst) {
            Err(keychain_unavailable())
        } else {
            Ok(())
        }
    }
}

impl EnvSecretStore for MemoryEnvSecrets {
    fn backend(&self) -> &'static str {
        "memory"
    }
    fn set(&self, key: &EnvSecretKey, value: &str) -> Result<(), HubError> {
        self.check()?;
        self.lock().insert(key.entry_name(), value.to_owned());
        Ok(())
    }
    fn get(&self, key: &EnvSecretKey) -> Result<Option<String>, HubError> {
        self.check()?;
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.lock().get(&key.entry_name()).cloned())
    }
    fn delete(&self, key: &EnvSecretKey) -> Result<(), HubError> {
        self.check()?;
        self.lock().remove(&key.entry_name());
        Ok(())
    }
}

/// Checks a variable name: a plain environment name, not one the launcher controls or one
/// that can change what code the agent runs. A plain (not secret) value must also not look like
/// a credential and must pass the existing override rules.
pub fn check_name(name: &str, secret: bool) -> Result<(), HubError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return Err(HubError::invalid(format!(
            "“{}” isn't a valid variable name. Use letters, digits and underscores, starting with a letter or underscore.",
            shown(name)
        )));
    }
    if launch_env::is_reserved_name(name) {
        return Err(HubError::invalid(format!(
            "Tamma sets {name} itself, or it can change which code the agent runs, so it can't be set here."
        )));
    }
    if !secret && launch_env::looks_like_credential(name) {
        return Err(HubError::invalid(format!(
            "{name} looks like a key or password. Turn on “Secret” so its value is kept in the system keychain."
        )));
    }
    if !secret
        && launch_env::is_forbidden_override(name)
        && !launch_env::is_plain_provider_setting(name)
    {
        return Err(HubError::invalid(format!(
            "{name} can't be set as a plain value: it could make the agent use other credentials. Turn on “Secret” to keep it in the system keychain."
        )));
    }
    Ok(())
}

/// Checks a value without ever repeating it.
pub fn check_value(name: &str, value: &str, secret: bool) -> Result<(), HubError> {
    let max = if secret {
        MAX_SECRET_VALUE
    } else {
        MAX_PLAIN_VALUE
    };
    if value.contains('\0') {
        return Err(HubError::invalid(format!(
            "The value of {name} contains a character that can't be used."
        )));
    }
    if secret && value.trim().is_empty() {
        return Err(HubError::invalid(format!(
            "Enter a value for {name}, or remove it."
        )));
    }
    if value.len() > max {
        return Err(HubError::invalid(format!(
            "The value of {name} is too long (at most {max} bytes)."
        )));
    }
    Ok(())
}

/// A name, cut short and stripped of control characters, safe to repeat in a message.
fn shown(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked_in_plain_english() {
        for ok in ["Z_AI_API_KEY", "MISTRAL_API_KEY", "OPENAI_API_KEY", "_X"] {
            check_name(ok, true).unwrap();
        }
        for ok in ["ACP_GLM_BASE_URL", "KIMI_MODEL_NAME", "MY_FLAG"] {
            check_name(ok, false).unwrap();
        }
        for bad in [
            "PATH",
            "Path",
            "HOME",
            "USERPROFILE",
            "LD_PRELOAD",
            "ld_library_path",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
            "PYTHONPATH",
            "BASH_ENV",
            "TAMMA_AGENT_SESSION",
            "TAMMA_ANYTHING",
            "XDG_CONFIG_HOME",
            "CLAUDE_CONFIG_DIR",
            "SSH_AUTH_SOCK",
        ] {
            for secret in [true, false] {
                let err = check_name(bad, secret).unwrap_err();
                assert!(
                    err.message.contains("can't be set here"),
                    "{bad}: {}",
                    err.message
                );
            }
        }
        for bad in ["", "1ABC", "A-B", "A B", "A=B", "É"] {
            assert!(check_name(bad, true).is_err(), "{bad}");
        }
        let err = check_name("Z_AI_API_KEY", false).unwrap_err();
        assert!(err.message.contains("Secret"));
        // Qwen Code's base URL and model may be plain; the rest of the family may not.
        check_name("OPENAI_BASE_URL", false).unwrap();
        check_name("openai_model", false).unwrap();
        assert!(check_name("OPENAI_ORG_ID", false).is_err());
        assert!(check_name("OPENAI_API_KEY", false).is_err());
        // Registration still refuses them.
        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("OPENAI_BASE_URL".to_owned(), "https://x".to_owned());
        assert!(launch_env::validate_overrides(&overrides).is_err());
        assert!(check_name(&"A".repeat(MAX_NAME + 1), true).is_err());
    }

    #[test]
    fn values_are_bounded_and_never_repeated() {
        check_value("K", "v", true).unwrap();
        check_value("K", "", false).unwrap();
        let long = "sk-canary-".repeat(2000);
        let err = check_value("K", &long, true).unwrap_err();
        assert!(!err.message.contains("canary"));
        let err = check_value("K", "sk-canary\0x", true).unwrap_err();
        assert!(!err.message.contains("canary"));
        assert!(check_value("K", "  ", true).is_err());
        assert!(check_value("K", &"x".repeat(MAX_PLAIN_VALUE + 1), false).is_err());
    }
}
