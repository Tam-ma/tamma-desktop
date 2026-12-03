//! Unattended data folders: the one check that decides whether a data folder may be set up
//! without Tamma Desktop (benchmark kits, CI).
//!
//! A folder becomes unattended only through [`init`], which refuses the default `~/.tamma`
//! and any folder that already holds something, and then writes [`MARKER_FILE`] inside it.
//! [`check`] accepts a folder only when it is not the default home and carries a marker
//! written for that same folder. A daemon started by Tamma Desktop calls [`revoke`], so a
//! folder Desktop has used is never unattended again.

use std::fmt;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Marker file written inside an unattended data folder.
pub const MARKER_FILE: &str = "unattended.json";

const MARKER_VERSION: u32 = 1;
const MAX_MARKER_BYTES: u64 = 4 * 1024;

/// Why a folder is not (or cannot become) an unattended data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No `--home` / `TAMMA_HOME` was given, or it names the default `~/.tamma`.
    DefaultHome,
    /// The path is relative or not a directory.
    InvalidPath,
    /// `init` was pointed at a folder that already holds something.
    NotEmpty,
    /// The folder carries no valid marker.
    NotMarked,
    /// The marker was written for another folder (copied or moved).
    WrongFolder,
    /// The folder or marker could not be read or written.
    Io(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::DefaultHome => f.write_str(
                "the default data folder (~/.tamma) is never unattended; set --home or \
                 TAMMA_HOME to a new, empty folder",
            ),
            Refusal::InvalidPath => f.write_str("the data folder must be an absolute folder path"),
            Refusal::NotEmpty => f.write_str(
                "the data folder already holds files; an unattended folder must start empty",
            ),
            Refusal::NotMarked => f.write_str(
                "not an unattended data folder; run `tamma unattended init` on a new, empty folder",
            ),
            Refusal::WrongFolder => {
                f.write_str("the unattended marker was written for another folder")
            }
            Refusal::Io(e) => write!(f, "cannot read the unattended marker: {e}"),
        }
    }
}

impl std::error::Error for Refusal {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    v: u32,
    home: PathBuf,
    created_at: String,
}

/// Canonical form of `path`, or of its parent joined with its name when it does not exist yet.
fn canonical_or_lexical(path: &Path) -> PathBuf {
    if let Ok(p) = std::fs::canonicalize(path) {
        return p;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|p| p.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

/// Whether `path` is the default data folder (`~/.tamma`).
pub fn is_default_home(path: &Path) -> bool {
    let Ok(default) = crate::paths::default_root() else {
        // Without a home directory there is no default folder to protect.
        return false;
    };
    canonical_or_lexical(path) == canonical_or_lexical(&default)
}

/// Marks `explicit` (the `--home` / `TAMMA_HOME` value) as an unattended data folder.
///
/// Refuses the default home, a missing value, and any folder that already holds something.
/// Creates the folder (owner-only) when it does not exist. Returns its canonical path.
pub fn init(explicit: Option<&Path>) -> Result<PathBuf, Refusal> {
    let path = explicit
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(Refusal::DefaultHome)?;
    if !path.is_absolute() {
        return Err(Refusal::InvalidPath);
    }
    if is_default_home(path) {
        return Err(Refusal::DefaultHome);
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_dir() => return Err(Refusal::InvalidPath),
        Ok(_) => {
            let mut entries = std::fs::read_dir(path).map_err(|e| Refusal::Io(e.to_string()))?;
            if entries.next().is_some() {
                return Err(Refusal::NotEmpty);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path).map_err(|e| Refusal::Io(e.to_string()))?;
        }
        Err(e) => return Err(Refusal::Io(e.to_string())),
    }
    restrict_dir(path);
    let home = std::fs::canonicalize(path).map_err(|e| Refusal::Io(e.to_string()))?;
    let marker = Marker {
        v: MARKER_VERSION,
        home: home.clone(),
        created_at: crate::now_rfc3339(),
    };
    let bytes = serde_json::to_vec_pretty(&marker).map_err(|e| Refusal::Io(e.to_string()))?;
    let mut file = create_private(&home.join(MARKER_FILE)).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => Refusal::NotEmpty,
        _ => Refusal::Io(e.to_string()),
    })?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| Refusal::Io(e.to_string()))?;
    Ok(home)
}

/// `Ok` only when `root` is an unattended data folder: not the default home, and carrying a
/// marker [`init`] wrote for this same folder.
pub fn check(root: &Path) -> Result<(), Refusal> {
    if is_default_home(root) {
        return Err(Refusal::DefaultHome);
    }
    let Ok(home) = std::fs::canonicalize(root) else {
        return Err(Refusal::NotMarked);
    };
    let path = home.join(MARKER_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(Refusal::NotMarked),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Refusal::NotMarked),
        Err(e) => return Err(Refusal::Io(e.to_string())),
    }
    let mut raw = Vec::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_MARKER_BYTES).read_to_end(&mut raw))
        .map_err(|e| Refusal::Io(e.to_string()))?;
    let marker: Marker = serde_json::from_slice(&raw).map_err(|_| Refusal::NotMarked)?;
    if marker.v != MARKER_VERSION {
        return Err(Refusal::NotMarked);
    }
    if marker.home != home {
        return Err(Refusal::WrongFolder);
    }
    Ok(())
}

/// Removes the marker, so `root` is never unattended again. Returns whether one existed.
pub fn revoke(root: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(root.join(MARKER_FILE)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(unix)]
fn restrict_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir(_path: &Path) {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn init_marks_only_new_empty_folders_and_check_follows_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh");
        assert_eq!(check(&fresh), Err(Refusal::NotMarked));
        let home = init(Some(&fresh)).unwrap();
        assert!(home.join(MARKER_FILE).is_file());
        assert_eq!(check(&fresh), Ok(()));
        // A second init finds the marker: the folder is no longer empty.
        assert_eq!(init(Some(&fresh)), Err(Refusal::NotEmpty));

        let used = dir.path().join("used");
        std::fs::create_dir(&used).unwrap();
        std::fs::write(used.join("tamma.db"), b"state").unwrap();
        assert_eq!(init(Some(&used)), Err(Refusal::NotEmpty));
        assert_eq!(check(&used), Err(Refusal::NotMarked));

        // A marker copied into another folder does not carry over.
        std::fs::copy(home.join(MARKER_FILE), used.join(MARKER_FILE)).unwrap();
        assert_eq!(check(&used), Err(Refusal::WrongFolder));

        assert_eq!(init(None), Err(Refusal::DefaultHome));
        assert_eq!(init(Some(Path::new("relative"))), Err(Refusal::InvalidPath));

        assert!(revoke(&fresh).unwrap());
        assert_eq!(check(&fresh), Err(Refusal::NotMarked));
        assert!(!revoke(&fresh).unwrap());
    }
}
