//! Cheap, cancellable folder sizes.
//!
//! A walk reads each folder once with `read_dir` and each entry's own metadata (never
//! following a symlink), so a link into another tree is counted as the link, not its target.
//! Files with several hard links are counted once per walk. The size is what the file takes on
//! disk (allocated blocks on Unix), so sparse files and APFS clones read as what they cost.
//! The walk checks its cancel flag every few hundred entries and stops early when asked.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Entries read between two looks at the cancel flag.
const CANCEL_EVERY: u64 = 256;

/// A folder's (or file's) size and how many files it holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    pub bytes: u64,
    pub files: u64,
}

impl Usage {
    pub(crate) fn add(&mut self, other: Usage) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.files = self.files.saturating_add(other.files);
    }
}

/// The walk was stopped before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cancelled;

/// What one entry takes on disk.
fn disk_bytes(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks().saturating_mul(512)
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

#[cfg(unix)]
fn inode(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    (meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn inode(_meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// The size of `path` (a file, a folder, or nothing). A missing path is empty; entries that
/// can't be read are skipped.
pub(crate) fn usage(path: &Path, cancel: &AtomicBool) -> Result<Usage, Cancelled> {
    usage_all(std::slice::from_ref(&path.to_path_buf()), cancel)
}

/// The size of several paths together, each hard-linked file counted once.
pub(crate) fn usage_all(paths: &[PathBuf], cancel: &AtomicBool) -> Result<Usage, Cancelled> {
    let mut seen = HashSet::new();
    let mut total = Usage::default();
    let mut stack: Vec<PathBuf> = Vec::new();
    let mut count = |meta: &std::fs::Metadata, total: &mut Usage| {
        if inode(meta).is_some_and(|key| !seen.insert(key)) {
            return;
        }
        total.add(Usage {
            bytes: disk_bytes(meta),
            files: 1,
        });
    };
    for path in paths {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => stack.push(path.clone()),
            Ok(meta) => count(&meta, &mut total),
            Err(_) => {}
        }
    }
    let mut read: u64 = 0;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            read += 1;
            if read.is_multiple_of(CANCEL_EVERY) && cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                count(&meta, &mut total);
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled);
    }
    Ok(total)
}

/// The folders between `root` and `path`, and `path`'s own name, refusing anything that isn't
/// strictly inside `root`.
type Below<'a> = (Vec<&'a std::ffi::OsStr>, &'a std::ffi::OsStr);

fn parts_below<'a>(root: &Path, path: &'a Path) -> std::io::Result<Below<'a>> {
    let parts: Option<Vec<_>> = path.strip_prefix(root).ok().and_then(|rest| {
        rest.components()
            .map(|c| match c {
                std::path::Component::Normal(p) => Some(p),
                _ => None,
            })
            .collect()
    });
    match parts.as_deref().and_then(<[_]>::split_last) {
        Some((name, above)) => Ok((above.to_vec(), name)),
        None => Err(refused(path, "not inside Tamma's folder")),
    }
}

fn refused(path: &Path, why: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("{}: {why}", path.display()),
    )
}

/// Refuses `path` unless it lies under `root` and every folder between them is a real folder,
/// not a symlink. Agents write inside some of these folders (a tool's cache, a run's temp
/// folder), so one could swap a folder for a link to somewhere else; clearing must never reach
/// through it. With `whole`, `path` itself must be a real folder too (it gets emptied, not
/// removed). A missing segment is fine: there is nothing below it to reach.
///
/// This gives a clear refusal up front; on Unix the removal itself also walks down through held
/// folder handles that refuse links ([`at`]), so a swap after this check can't redirect it.
pub(crate) fn check_inside(root: &Path, path: &Path, whole: bool) -> std::io::Result<()> {
    let (mut parts, name) = parts_below(root, path)?;
    if whole {
        parts.push(name);
    }
    let mut at = root.to_path_buf();
    for part in &parts {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            // `is_dir` on a link's own metadata is false, so this refuses links too.
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(refused(path, "a folder on the way is a link or a file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Removes `path` (a file or a folder under `root`) and returns what it took. Never follows a
/// symlink: a link is removed as a link, and a link among the folders above it refuses.
pub(crate) fn remove(root: &Path, path: &Path) -> std::io::Result<Usage> {
    check_inside(root, path, false)?;
    let size = usage(path, &AtomicBool::new(false)).unwrap_or_default();
    at::remove(root, path)?;
    Ok(size)
}

/// Removes everything inside `dir` (a real folder under `root`, kept itself) and returns what
/// it took.
pub(crate) fn empty(root: &Path, dir: &Path) -> std::io::Result<Usage> {
    check_inside(root, dir, true)?;
    let size = usage(dir, &AtomicBool::new(false)).unwrap_or_default();
    at::empty(root, dir)?;
    Ok(size)
}

/// Empties a file under `root` in place (its writer keeps appending) and returns what it took.
/// The file itself must not be a link either.
pub(crate) fn truncate(root: &Path, path: &Path) -> std::io::Result<Usage> {
    check_inside(root, path, false)?;
    let size = usage(path, &AtomicBool::new(false)).unwrap_or_default();
    at::truncate(root, path)?;
    Ok(size)
}

/// Removal through held folder handles: `root` is opened once, each folder below it is opened
/// relative to its parent with `O_NOFOLLOW`, and every delete is relative to the handle of the
/// folder it is in. A folder swapped for a link at any moment fails to open (`ELOOP`) instead
/// of being followed.
#[cfg(unix)]
mod at {
    use std::ffi::{CString, OsStr};
    use std::os::fd::{AsFd, OwnedFd};
    use std::path::Path;

    use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags};
    use rustix::io::Errno;

    const DIR: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);

    /// Opens `root` (which may itself be a link the person chose) and then each of `parts`
    /// without following links. `None` when a part is missing.
    fn open_below(root: &Path, parts: &[&OsStr]) -> std::io::Result<Option<OwnedFd>> {
        let mut fd = rfs::open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        for part in parts {
            match rfs::openat(&fd, *part, DIR, Mode::empty()) {
                Ok(next) => fd = next,
                Err(Errno::NOENT) => return Ok(None),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Some(fd))
    }

    /// Removes `name` inside the folder `dir`: a file or link is unlinked, a folder is emptied
    /// through its own handle and then removed.
    fn remove_in(dir: impl AsFd, name: &OsStr) -> std::io::Result<()> {
        let dir = dir.as_fd();
        let st = match rfs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
            empty_fd(&rfs::openat(dir, name, DIR, Mode::empty())?)?;
            rfs::unlinkat(dir, name, AtFlags::REMOVEDIR)?;
        } else {
            rfs::unlinkat(dir, name, AtFlags::empty())?;
        }
        Ok(())
    }

    fn empty_fd(dir: &OwnedFd) -> std::io::Result<()> {
        let mut names: Vec<CString> = Vec::new();
        for entry in rfs::Dir::read_from(dir)? {
            let name = entry?.file_name().to_owned();
            if name.as_bytes() != b"." && name.as_bytes() != b".." {
                names.push(name);
            }
        }
        for name in names {
            use std::os::unix::ffi::OsStrExt;
            remove_in(dir, OsStr::from_bytes(name.as_bytes()))?;
        }
        Ok(())
    }

    pub(super) fn remove(root: &Path, path: &Path) -> std::io::Result<()> {
        let (above, name) = super::parts_below(root, path)?;
        match open_below(root, &above)? {
            Some(parent) => remove_in(&parent, name),
            None => Ok(()),
        }
    }

    pub(super) fn empty(root: &Path, dir: &Path) -> std::io::Result<()> {
        let (mut parts, name) = super::parts_below(root, dir)?;
        parts.push(name);
        match open_below(root, &parts)? {
            Some(fd) => empty_fd(&fd),
            None => Ok(()),
        }
    }

    pub(super) fn truncate(root: &Path, path: &Path) -> std::io::Result<()> {
        let (above, name) = super::parts_below(root, path)?;
        let Some(parent) = open_below(root, &above)? else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        let fd = rfs::openat(
            &parent,
            name,
            OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        rfs::ftruncate(&fd, 0)?;
        Ok(())
    }
}

/// Elsewhere (Windows), the up-front [`check_inside`] is the guard; `remove_dir_all` removes
/// links inside as links and never follows them.
#[cfg(not(unix))]
mod at {
    use std::path::Path;

    pub(super) fn remove(_root: &Path, path: &Path) -> std::io::Result<()> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if meta.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    }

    pub(super) fn empty(root: &Path, dir: &Path) -> std::io::Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries.flatten() {
            remove(root, &entry.path())?;
        }
        Ok(())
    }

    pub(super) fn truncate(_root: &Path, path: &Path) -> std::io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .set_len(0)
    }
}

/// The handle walk on its own, as if a link were swapped in after [`check_inside`] looked.
#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::Path;

    use super::at;

    fn tree() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        std::fs::write(root.join("real/sub/f"), b"x").unwrap();
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::write(outside.join("sub/f"), b"keep").unwrap();
        std::fs::write(outside.join("log"), b"keep").unwrap();
        symlink(&outside, root.join("link")).unwrap();
        symlink(outside.join("log"), root.join("log")).unwrap();
        (dir, root, outside)
    }

    fn kept(outside: &Path) {
        assert_eq!(std::fs::read(outside.join("sub/f")).unwrap(), b"keep");
        assert_eq!(std::fs::read(outside.join("log")).unwrap(), b"keep");
    }

    #[test]
    fn the_handle_walk_never_follows_a_link() {
        let (_dir, root, outside) = tree();
        assert!(at::remove(&root, &root.join("link/sub")).is_err());
        assert!(at::empty(&root, &root.join("link/sub")).is_err());
        assert!(at::empty(&root, &root.join("link")).is_err());
        assert!(at::truncate(&root, &root.join("log")).is_err());
        assert!(at::truncate(&root, &root.join("link/log")).is_err());
        kept(&outside);

        // A link that is itself the thing to go is removed as a link; its target stays.
        at::remove(&root, &root.join("link")).unwrap();
        assert!(std::fs::symlink_metadata(root.join("link")).is_err());
        kept(&outside);

        // Real folders go, nested ones included, and an emptied folder stays.
        at::empty(&root, &root.join("real")).unwrap();
        assert!(root.join("real").is_dir() && !root.join("real/sub").exists());
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        at::remove(&root, &root.join("real")).unwrap();
        assert!(!root.join("real").exists());
    }

    #[test]
    fn missing_parents_clear_nothing_and_unreadable_ones_refuse() {
        let (_dir, root, _outside) = tree();
        at::remove(&root, &root.join("gone/deeper")).unwrap();
        at::empty(&root, &root.join("gone/deeper")).unwrap();
        assert_eq!(
            at::truncate(&root, &root.join("gone/x"))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        // A folder that can be listed but not searched: its entries can't be looked at.
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("f"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o400)).unwrap();
        let err = at::remove(&root, &locked.join("f"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            err.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(locked.join("f").exists());
    }
}
