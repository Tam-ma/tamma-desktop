//! The TypeSafe key for live runs: a key file (`--key-file`), else `TAMMA_JEV_KEY`, else the OS
//! keychain entry Tamma's daemon stores. Never the key itself on the command line.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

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
    File,
    Env,
    Keychain,
}

/// Largest key file read. A key is far shorter; anything bigger is not a key file.
const KEY_FILE_MAX: u64 = 4096;

/// Reads the key from a file the current user alone can read. Refused (fail closed): a missing
/// file, a symlink, anything but a regular file, and on Unix a file owned by someone else or
/// with any group or other permission bit (it must be 0600 or 0400). One trailing newline is
/// trimmed. Errors never name the path or echo the contents.
pub fn read_key_file(path: &Path) -> Result<Secret, String> {
    read_key_file_with_metadata(path, std::fs::File::metadata)
}

fn read_key_file_with_metadata(
    path: &Path,
    metadata: impl FnOnce(&std::fs::File) -> std::io::Result<std::fs::Metadata>,
) -> Result<Secret, String> {
    let refuse = |why: &str| format!("--key-file refused: {why}");
    let link = std::fs::symlink_metadata(path).map_err(|_| refuse("it cannot be read"))?;
    if link.file_type().is_symlink() {
        return Err(refuse("it is a symlink"));
    }
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A symlink swapped in after the check above still fails to open.
        open.custom_flags(nix::libc::O_NOFOLLOW);
    }
    let file = open.open(path).map_err(|_| refuse("it cannot be read"))?;
    // Checked on the opened file itself, so the checks and the read see the same file.
    let meta = metadata(&file).map_err(|_| refuse("it cannot be read"))?;
    if !meta.is_file() {
        return Err(refuse("it is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() {
            return Err(refuse("it is not owned by the current user"));
        }
        if meta.mode() & 0o077 != 0 {
            return Err(refuse("group or others can access it; run chmod 600 on it"));
        }
    }
    if meta.len() > KEY_FILE_MAX {
        return Err(refuse("it is too large to be a key"));
    }
    let mut text = String::new();
    file.take(KEY_FILE_MAX + 1)
        .read_to_string(&mut text)
        .map_err(|_| refuse("it is not UTF-8 text"))?;
    let key = text
        .strip_suffix('\n')
        .map(|k| k.strip_suffix('\r').unwrap_or(k))
        .unwrap_or(&text);
    if key.trim().is_empty() || key.trim() != key || key.contains(['\n', '\r']) {
        return Err(refuse("it must hold the key alone, on one line"));
    }
    Ok(Secret::new(key).expect("invariant: non-empty single-line key <= 4097 bytes is valid"))
}

/// Picks the key: a key file wins, then the environment variable, then the keychain lookup.
/// A given key file that is refused fails the run; it never falls back.
pub fn resolve(
    key_file: Option<&Path>,
    env: Option<String>,
    keychain: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<(Secret, KeySource), String> {
    if let Some(path) = key_file {
        return Ok((read_key_file(path)?, KeySource::File));
    }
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

/// Reads the key in-process through the OS credential API (the Security framework on macOS),
/// never by running the `security` tool, so the OS asks the person before handing it over.
fn read_keychain(state_root: Option<PathBuf>) -> Result<Option<String>, String> {
    tamma_core::os_keychain::forbid_in_tests(KEYCHAIN_SERVICE);
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, &keychain_scope(state_root)?)
        .map_err(|_| "OS credential store unavailable".to_owned())?;
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("OS credential store unavailable".into()),
    }
}

/// Loads the live key: `key_file` when given, else the environment, else the keychain entry
/// for `state_root` (default `$TAMMA_HOME` or `~/.tamma`, as the daemon's).
pub fn load(
    key_file: Option<&Path>,
    state_root: Option<PathBuf>,
) -> Result<(Secret, KeySource), String> {
    resolve(key_file, std::env::var(KEY_ENV).ok(), || {
        read_keychain(state_root)
    })
}

#[cfg(test)]
mod metadata_tests;
