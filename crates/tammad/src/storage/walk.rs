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

/// Refuses `path` unless it lies under `root` and every folder between them is a real folder,
/// not a symlink. Agents write inside some of these folders (a tool's cache, a run's temp
/// folder), so one could swap a folder for a link to somewhere else; clearing must never reach
/// through it. With `whole`, `path` itself must be a real folder too (it gets emptied, not
/// removed). A missing segment is fine: there is nothing below it to reach.
pub(crate) fn check_inside(root: &Path, path: &Path, whole: bool) -> std::io::Result<()> {
    let refuse = |why: &str| {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{}: {why}", path.display()),
        ))
    };
    let Ok(rest) = path.strip_prefix(root) else {
        return refuse("not inside Tamma's folder");
    };
    let parts: Vec<_> = rest.components().collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return refuse("not inside Tamma's folder");
    }
    let checked = if whole { parts.len() } else { parts.len() - 1 };
    let mut at = root.to_path_buf();
    for part in &parts[..checked] {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            // `is_dir` on a link's own metadata is false, so this refuses links too.
            Ok(m) if m.is_dir() => {}
            Ok(_) => return refuse("a folder on the way is a link or a file"),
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
    remove_checked(path)
}

fn remove_checked(path: &Path) -> std::io::Result<Usage> {
    let size = usage(path, &AtomicBool::new(false)).unwrap_or_default();
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Usage::default()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        // `remove_dir_all` removes links inside as links and never follows them.
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(size)
}

/// Removes everything inside `dir` (a real folder under `root`, kept itself) and returns what
/// it took.
pub(crate) fn empty(root: &Path, dir: &Path) -> std::io::Result<Usage> {
    check_inside(root, dir, true)?;
    let mut freed = Usage::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(freed),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        freed.add(remove_checked(&entry.path())?);
    }
    Ok(freed)
}

/// Empties a file under `root` in place (its writer keeps appending) and returns what it took.
/// The file itself must not be a link either.
pub(crate) fn truncate(root: &Path, path: &Path) -> std::io::Result<Usage> {
    check_inside(root, path, false)?;
    let size = usage(path, &AtomicBool::new(false)).unwrap_or_default();
    let mut open = std::fs::OpenOptions::new();
    open.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW);
    }
    open.open(path)?.set_len(0)?;
    Ok(size)
}
