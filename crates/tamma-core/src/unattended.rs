//! Unattended data folders: the one check that decides whether a data folder may be set up
//! without Tamma Desktop (benchmark kits, CI).
//!
//! A folder becomes unattended only through [`init`], which refuses the default `~/.tamma`
//! (under any alias: `..`, a symlink, another letter case on macOS / Windows) and any folder
//! that already holds something, and then writes [`MARKER_FILE`] inside it.
//! [`check`] accepts a folder only when it is not the default home, carries a marker written
//! for that same folder, and is not sealed.
//!
//! * A daemon started by Tamma Desktop calls [`revoke`], so a folder Desktop has used is never
//!   unattended again.
//! * The daemon calls [`seal`] before the first agent process, terminal or provider turn
//!   starts: setup is over once anything runs, so nothing an agent starts can pass as the
//!   setup kit. [`origin`] still tells such a folder apart afterwards.

use std::fmt;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Marker file written inside an unattended data folder.
pub const MARKER_FILE: &str = "unattended.json";

/// Replaces the marker once an agent or turn is about to run: setup is closed for good.
pub const SEALED_FILE: &str = "unattended.sealed";

/// Environment variables that carry setup secrets (`tamma unattended`, `tamma ai login`).
/// They are never passed on to the daemon, terminals or agents.
pub const SECRET_ENV: [&str; 2] = ["TAMMA_JEV_KEY", "TAMMA_SEAT_JWT"];

const MARKER_VERSION: u32 = 1;
const MAX_MARKER_BYTES: u64 = 4 * 1024;

/// Why a folder is not (or cannot become) an unattended data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No `--home` / `TAMMA_HOME` was given, or it names the default `~/.tamma`.
    DefaultHome,
    /// The path is relative, holds `..`, or is not a directory.
    InvalidPath,
    /// `init` was pointed at a folder that already holds something.
    NotEmpty,
    /// The folder carries no valid marker.
    NotMarked,
    /// The marker was written for another folder (copied or moved).
    WrongFolder,
    /// An agent has run in this folder: setup is closed.
    Sealed,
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
            Refusal::InvalidPath => {
                f.write_str("the data folder must be an absolute folder path without `..`")
            }
            Refusal::NotEmpty => f.write_str(
                "the data folder already holds files; an unattended folder must start empty",
            ),
            Refusal::NotMarked => f.write_str(
                "not an unattended data folder; run `tamma unattended init` on a new, empty folder",
            ),
            Refusal::WrongFolder => {
                f.write_str("the unattended marker was written for another folder")
            }
            Refusal::Sealed => f.write_str(
                "an agent or turn has already run in this data folder; unattended setup is closed",
            ),
            Refusal::Io(e) => write!(f, "cannot use the unattended marker: {e}"),
        }
    }
}

impl std::error::Error for Refusal {}

fn io(e: std::io::Error) -> Refusal {
    Refusal::Io(e.to_string())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    v: u32,
    home: PathBuf,
    created_at: String,
}

/// Whether two canonical paths name the same folder. macOS and Windows file systems ignore
/// letter case by default, so the comparison does too there.
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(any(target_os = "macos", windows)) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Canonical form of `path`; for a path that does not exist yet, its deepest existing
/// ancestor canonicalized, plus the rest with `.` and `..` resolved lexically.
fn canonical_or_lexical(path: &Path) -> PathBuf {
    if let Ok(p) = std::fs::canonicalize(path) {
        return p;
    }
    let mut rest = Vec::new();
    let mut cur = path;
    while let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) {
        rest.push(name.to_owned());
        if let Ok(base) = std::fs::canonicalize(parent) {
            let mut out = base;
            for name in rest.iter().rev() {
                out.push(name);
            }
            return lexical(&out);
        }
        cur = parent;
    }
    lexical(path)
}

/// `path` with `.` dropped and `..` applied lexically.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_default_for(path: &Path, default: Option<&Path>) -> bool {
    default.is_some_and(|d| same_path(&canonical_or_lexical(path), &canonical_or_lexical(d)))
}

/// Whether `path` is the default data folder (`~/.tamma`), under any alias.
pub fn is_default_home(path: &Path) -> bool {
    is_default_for(path, crate::paths::default_root().ok().as_deref())
}

/// Marks `explicit` (the `--home` / `TAMMA_HOME` value) as an unattended data folder.
///
/// Refuses the default home, a missing value, a path with `..`, and any folder that already
/// holds something. Creates the folder (owner-only) when it does not exist. Returns its
/// canonical path.
pub fn init(explicit: Option<&Path>) -> Result<PathBuf, Refusal> {
    init_with(explicit, crate::paths::default_root().ok().as_deref())
}

fn init_with(explicit: Option<&Path>, default: Option<&Path>) -> Result<PathBuf, Refusal> {
    let path = explicit
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(Refusal::DefaultHome)?;
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(Refusal::InvalidPath);
    }
    if is_default_for(path, default) {
        return Err(Refusal::DefaultHome);
    }
    let mut created = false;
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_dir() => return Err(Refusal::InvalidPath),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            match std::fs::create_dir(path) {
                Ok(()) => created = true,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
        Err(e) => return Err(io(e)),
    }
    let home = std::fs::canonicalize(path).map_err(io)?;
    // Again on the real folder: a symlink or another spelling may still lead to the default.
    if is_default_for(&home, default) {
        if created {
            let _ = std::fs::remove_dir(&home);
        }
        return Err(Refusal::DefaultHome);
    }
    if !entries(&home)?.is_empty() {
        return Err(Refusal::NotEmpty);
    }
    restrict_dir(&home);
    let marker = Marker {
        v: MARKER_VERSION,
        home: home.clone(),
        created_at: crate::now_rfc3339(),
    };
    let bytes = serde_json::to_vec_pretty(&marker).map_err(|e| Refusal::Io(e.to_string()))?;
    write_atomic(&home, MARKER_FILE, &bytes)?;
    // Something else (a daemon) may have started here meanwhile: then the folder is not new.
    if entries(&home)? != [MARKER_FILE] {
        let _ = std::fs::remove_file(home.join(MARKER_FILE));
        return Err(Refusal::NotEmpty);
    }
    Ok(home)
}

/// `Ok` only when `root` is an unattended data folder whose setup is still open: not the
/// default home, carrying a marker [`init`] wrote for this same folder, and not
/// [sealed](seal).
pub fn check(root: &Path) -> Result<(), Refusal> {
    check_with(root, crate::paths::default_root().ok().as_deref())
}

fn check_with(root: &Path, default: Option<&Path>) -> Result<(), Refusal> {
    let home = canonical_non_default(root, default)?;
    if is_sealed(&home) {
        return Err(Refusal::Sealed);
    }
    read_record(&home, MARKER_FILE)
}

/// Whether `home` began as an unattended data folder (benchmark kits): it carries a valid
/// marker (setup open) or a valid seal (setup over, runs started). `false` for the default
/// home and for any folder Tamma Desktop has opened.
pub fn origin(home: &Path) -> bool {
    origin_with(home, crate::paths::default_root().ok().as_deref())
}

fn origin_with(home: &Path, default: Option<&Path>) -> bool {
    canonical_non_default(home, default).is_ok_and(|home| {
        read_record(&home, MARKER_FILE).is_ok() || read_record(&home, SEALED_FILE).is_ok()
    })
}

/// The canonical folder, refused when it is (an alias of) the default home.
fn canonical_non_default(root: &Path, default: Option<&Path>) -> Result<PathBuf, Refusal> {
    if is_default_for(root, default) {
        return Err(Refusal::DefaultHome);
    }
    let Ok(home) = std::fs::canonicalize(root) else {
        return Err(Refusal::NotMarked);
    };
    if is_default_for(&home, default) {
        return Err(Refusal::DefaultHome);
    }
    Ok(home)
}

/// Reads the marker or seal `name` in canonical `home`: a regular file (never a symlink)
/// written for this same folder.
fn read_record(home: &Path, name: &str) -> Result<(), Refusal> {
    let path = home.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(Refusal::NotMarked),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Refusal::NotMarked),
        Err(e) => return Err(io(e)),
    }
    let mut raw = Vec::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_MARKER_BYTES).read_to_end(&mut raw))
        .map_err(io)?;
    let record: Marker = serde_json::from_slice(&raw).map_err(|_| Refusal::NotMarked)?;
    if record.v != MARKER_VERSION {
        return Err(Refusal::NotMarked);
    }
    if record.home != home {
        return Err(Refusal::WrongFolder);
    }
    Ok(())
}

/// Ends unattended setup in `root` for good (an agent or turn is about to run): writes
/// [`SEALED_FILE`] for this folder, then removes the marker. Without the marker, deleting the
/// seal reopens nothing: [`init`] needs an empty folder. Fails when either step fails.
pub fn seal(root: &Path) -> std::io::Result<()> {
    let home = std::fs::canonicalize(root)?;
    let record = Marker {
        v: MARKER_VERSION,
        home: home.clone(),
        created_at: crate::now_rfc3339(),
    };
    let bytes = serde_json::to_vec_pretty(&record).map_err(std::io::Error::other)?;
    write_atomic(&home, SEALED_FILE, &bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    remove_if_present(&home.join(MARKER_FILE)).map(drop)
}

/// Whether setup in `root` is closed. Anything but a clean "not there" counts as sealed.
pub fn is_sealed(root: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(root.join(SEALED_FILE)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// Removes the marker and the seal (Tamma Desktop opened the folder), so `root` is neither
/// unattended nor of unattended [origin] again. Returns whether either existed.
pub fn revoke(root: &Path) -> std::io::Result<bool> {
    let marker = remove_if_present(&root.join(MARKER_FILE))?;
    let seal = remove_if_present(&root.join(SEALED_FILE))?;
    Ok(marker || seal)
}

fn remove_if_present(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn entries(dir: &Path) -> Result<Vec<String>, Refusal> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io)? {
        names.push(
            entry
                .map_err(io)?
                .file_name()
                .to_string_lossy()
                .into_owned(),
        );
    }
    Ok(names)
}

/// Writes `dir/name` through a private temp file and a rename, so no reader sees it partial.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), Refusal> {
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = create_private(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, dir.join(name))) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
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
        let default = dir.path().join("u").join(".tamma");
        let d = Some(default.as_path());
        let fresh = dir.path().join("fresh");
        assert_eq!(check_with(&fresh, d), Err(Refusal::NotMarked));
        let home = init_with(Some(&fresh), d).unwrap();
        assert_eq!(entries(&home).unwrap(), [MARKER_FILE]);
        assert_eq!(check_with(&fresh, d), Ok(()));
        // A second init finds the marker: the folder is no longer empty.
        assert_eq!(init_with(Some(&fresh), d), Err(Refusal::NotEmpty));

        let used = dir.path().join("used");
        std::fs::create_dir(&used).unwrap();
        std::fs::write(used.join("tamma.db"), b"state").unwrap();
        assert_eq!(init_with(Some(&used), d), Err(Refusal::NotEmpty));
        assert_eq!(check_with(&used, d), Err(Refusal::NotMarked));

        // A marker copied into another folder does not carry over.
        std::fs::copy(home.join(MARKER_FILE), used.join(MARKER_FILE)).unwrap();
        assert_eq!(check_with(&used, d), Err(Refusal::WrongFolder));

        assert_eq!(init_with(None, d), Err(Refusal::DefaultHome));
        assert_eq!(
            init_with(Some(Path::new("relative")), d),
            Err(Refusal::InvalidPath)
        );

        assert!(origin_with(&fresh, d));
        assert!(!origin_with(&used, d));

        // Sealed before an agent runs: the marker is gone, the folder keeps its origin.
        seal(&home).unwrap();
        assert!(is_sealed(&home));
        assert!(!home.join(MARKER_FILE).exists());
        assert_eq!(check_with(&fresh, d), Err(Refusal::Sealed));
        assert!(origin_with(&fresh, d));
        // Deleting the seal reopens nothing.
        std::fs::remove_file(home.join(SEALED_FILE)).unwrap();
        assert_eq!(check_with(&fresh, d), Err(Refusal::NotMarked));
        assert!(!origin_with(&fresh, d));
        // A used folder holds the daemon's state, so it can't be marked again either.
        std::fs::write(home.join("tamma.db"), b"state").unwrap();
        assert_eq!(init_with(Some(&fresh), d), Err(Refusal::NotEmpty));
    }

    #[test]
    fn a_desktop_folder_is_of_no_unattended_origin() {
        let dir = tempfile::tempdir().unwrap();
        let default = dir.path().join("u").join(".tamma");
        let d = Some(default.as_path());
        let marked = init_with(Some(&dir.path().join("m")), d).unwrap();
        let sealed = init_with(Some(&dir.path().join("s")), d).unwrap();
        seal(&sealed).unwrap();
        assert!(origin_with(&marked, d) && origin_with(&sealed, d));
        // Desktop opened both: neither marker nor seal survives.
        assert!(revoke(&marked).unwrap());
        assert!(revoke(&sealed).unwrap());
        assert!(!origin_with(&marked, d) && !origin_with(&sealed, d));
        assert!(!revoke(&sealed).unwrap());
        // A seal copied from another folder does not count either.
        let other = init_with(Some(&dir.path().join("o")), d).unwrap();
        seal(&other).unwrap();
        std::fs::copy(other.join(SEALED_FILE), marked.join(SEALED_FILE)).unwrap();
        assert!(!origin_with(&marked, d));
        assert!(!origin_with(&default, d));
    }

    #[test]
    fn dot_dot_never_reaches_a_used_folder() {
        let dir = tempfile::tempdir().unwrap();
        let default = dir.path().join("u").join(".tamma");
        let used = dir.path().join("used");
        std::fs::create_dir(&used).unwrap();
        std::fs::write(used.join("tamma.db"), b"state").unwrap();
        let tricky = used.join("nonexistent").join("..");
        assert_eq!(
            init_with(Some(&tricky), Some(&default)),
            Err(Refusal::InvalidPath)
        );
        assert!(!used.join("nonexistent").exists());
        assert!(!used.join(MARKER_FILE).exists());
        // `..` to the default home is refused too, and creates nothing.
        let via = dir.path().join("u").join("x").join("..").join(".tamma");
        assert_eq!(
            init_with(Some(&via), Some(&default)),
            Err(Refusal::InvalidPath)
        );
        assert!(!default.exists());
        // The default spelled with `.` segments, while it does not exist yet.
        let dotted = dir.path().join("u").join(".").join(".tamma");
        assert!(is_default_for(&dotted, Some(&default)));
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn another_letter_case_of_the_default_home_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let default = dir.path().join("u").join(".tamma");
        let upper = dir.path().join("u").join(".TAMMA");
        // Before the default exists, and after.
        assert_eq!(
            init_with(Some(&upper), Some(&default)),
            Err(Refusal::DefaultHome)
        );
        assert!(!upper.exists());
        std::fs::create_dir_all(&default).unwrap();
        assert_eq!(
            init_with(Some(&upper), Some(&default)),
            Err(Refusal::DefaultHome)
        );
        assert_eq!(
            check_with(&upper, Some(&default)),
            Err(Refusal::DefaultHome)
        );
        assert!(!default.join(MARKER_FILE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_the_default_home_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let default = dir.path().join("u").join(".tamma");
        std::fs::create_dir_all(&default).unwrap();
        let link = dir.path().join("kit");
        std::os::unix::fs::symlink(&default, &link).unwrap();
        assert_eq!(
            init_with(Some(&link), Some(&default)),
            Err(Refusal::DefaultHome)
        );
        assert!(!default.join(MARKER_FILE).exists());
        // A hand-placed marker in the default home is refused through the link as well.
        let home = std::fs::canonicalize(&default).unwrap();
        std::fs::write(
            default.join(MARKER_FILE),
            serde_json::to_vec(&Marker {
                v: 1,
                home,
                created_at: "x".into(),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(check_with(&link, Some(&default)), Err(Refusal::DefaultHome));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_marker_is_not_a_marker() {
        let dir = tempfile::tempdir().unwrap();
        let default = dir.path().join("u").join(".tamma");
        let a = init_with(Some(&dir.path().join("a")), Some(&default)).unwrap();
        let b = dir.path().join("b");
        std::fs::create_dir(&b).unwrap();
        std::os::unix::fs::symlink(a.join(MARKER_FILE), b.join(MARKER_FILE)).unwrap();
        assert_eq!(check_with(&b, Some(&default)), Err(Refusal::NotMarked));
    }
}
