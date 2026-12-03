//! The TypeSafe key for live runs: `TAMMA_JEV_KEY`, or the OS keychain entry Tamma's daemon
//! stores. Never from the command line.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tamma_connectors::vault::Secret;
use tamma_core::StateRoot;

pub const KEY_ENV: &str = "TAMMA_JEV_KEY";
/// Keychain service the daemon uses (`tammad::decisions::keychain`).
pub const KEYCHAIN_SERVICE: &str = "app.tamma.desktop.jev";

/// Keychain account for a daemon state root: the SHA-256 of its canonical path.
pub fn keychain_account(root: &Path) -> String {
    hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()))
}

/// Where the key came from (for the report; never the key itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    Env,
    Keychain,
}

/// Picks the key: the environment variable wins, then the keychain lookup.
pub fn resolve(
    env: Option<String>,
    keychain: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<(Secret, KeySource), String> {
    let invalid = |_| "the stored key is not a valid credential".to_owned();
    if let Some(value) = env.filter(|v| !v.trim().is_empty()) {
        return Ok((Secret::new(value.trim()).map_err(invalid)?, KeySource::Env));
    }
    match keychain()? {
        Some(value) => Ok((Secret::new(value).map_err(invalid)?, KeySource::Keychain)),
        None => Err(format!(
            "no Jev key: save one in Tamma (Settings → Fast decisions) or set {KEY_ENV}"
        )),
    }
}

/// The keychain account for a state folder: `state_root` when given, else the daemon's own
/// choice (`$TAMMA_HOME`, then `~/.tamma`).
pub fn keychain_scope(state_root: Option<PathBuf>) -> Result<String, String> {
    let root = match state_root {
        Some(path) => StateRoot::resolve_from(Some(path)),
        None => StateRoot::resolve(),
    }
    .map_err(|_| "cannot open the Tamma state folder".to_owned())?;
    Ok(keychain_account(root.path()))
}

fn read_keychain(state_root: Option<PathBuf>) -> Result<Option<String>, String> {
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, &keychain_scope(state_root)?)
        .map_err(|_| "OS credential store unavailable".to_owned())?;
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("OS credential store unavailable".into()),
    }
}

/// Loads the live key. `state_root` defaults to `$TAMMA_HOME` or `~/.tamma`, as the daemon's.
pub fn load(state_root: Option<PathBuf>) -> Result<(Secret, KeySource), String> {
    resolve(std::env::var(KEY_ENV).ok(), || read_keychain(state_root))
}
