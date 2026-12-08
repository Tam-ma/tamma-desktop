//! Every look the classifier takes at this computer: its disk (a file's kind, a link's target,
//! a folder's entries, a git file's text) and the environment this process passes on.
//!
//! On the desktop the agent runs on this computer, so the classifier looks there. A reader that
//! classifies a call for another computer (`tamma-shell-reader`, which the SaaS runs beside its
//! API, never on the runner) calls [`go_offline`] once at start: from then on, for the whole
//! process, this computer's disk and environment are never consulted. Every probe answers as if
//! nothing were there: no file, folder or link exists, no file can be read, no variable is set.
//! Paths then resolve as written against the call's context, and each rule that needs a fact
//! only the disk could give takes its fail-closed branch, as it does on the desktop for a path
//! that does not exist.
//!
//! The switch only ever turns on, so a classification never sees a mix of the two.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static OFFLINE: AtomicBool = AtomicBool::new(false);

/// Stops every later look at this computer's disk and environment, for the rest of the process.
pub fn go_offline() {
    OFFLINE.store(true, Ordering::SeqCst);
}

/// Whether [`go_offline`] ran.
pub fn offline() -> bool {
    OFFLINE.load(Ordering::SeqCst)
}

fn absent<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "this computer's disk is not consulted",
    ))
}

/// [`tamma_core::paths::canonicalize`]; offline, no path exists.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    if offline() {
        return absent();
    }
    tamma_core::paths::canonicalize(path)
}

/// `std::fs::metadata`; offline, no path exists.
pub fn metadata(path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    if offline() {
        return absent();
    }
    std::fs::metadata(path)
}

/// `std::fs::symlink_metadata`; offline, no path exists. Looked at once per decision
/// ([`tamma_core::paths::looked_once`]): one approval's checks ask the same few paths many
/// times, and on Windows each look costs far more than the check around it.
pub fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    if offline() {
        return absent();
    }
    let path = path.as_ref();
    tamma_core::paths::looked_once("symlink_metadata", path, || {
        std::fs::symlink_metadata(path).map_err(|e| (e.kind(), e.to_string()))
    })
    .map_err(|(kind, text)| io::Error::new(kind, text))
}

/// `std::fs::read_dir`; offline, no folder exists.
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<std::fs::ReadDir> {
    if offline() {
        return absent();
    }
    std::fs::read_dir(path)
}

/// `std::fs::read_link`; offline, no link exists.
pub fn read_link(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    if offline() {
        return absent();
    }
    std::fs::read_link(path)
}

/// `std::fs::read`; offline, no file exists.
pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    if offline() {
        return absent();
    }
    std::fs::read(path)
}

/// `std::fs::read_to_string`; offline, no file exists.
pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    if offline() {
        return absent();
    }
    std::fs::read_to_string(path)
}

/// `Path::exists`; offline, false.
pub fn exists(path: impl AsRef<Path>) -> bool {
    !offline() && path.as_ref().exists()
}

/// `Path::is_dir`; offline, false.
pub fn is_dir(path: impl AsRef<Path>) -> bool {
    !offline() && path.as_ref().is_dir()
}

/// `Path::is_file`; offline, false.
pub fn is_file(path: impl AsRef<Path>) -> bool {
    !offline() && path.as_ref().is_file()
}

/// `std::env::var_os`; offline, nothing is set.
pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    if offline() {
        return None;
    }
    std::env::var_os(key)
}

/// `std::env::var`; offline, nothing is set.
pub fn var(key: impl AsRef<OsStr>) -> Result<String, std::env::VarError> {
    if offline() {
        return Err(std::env::VarError::NotPresent);
    }
    std::env::var(key)
}

/// `std::env::vars_os`; offline, nothing is set.
pub fn vars_os() -> Vec<(OsString, OsString)> {
    if offline() {
        return Vec::new();
    }
    std::env::vars_os().collect()
}
