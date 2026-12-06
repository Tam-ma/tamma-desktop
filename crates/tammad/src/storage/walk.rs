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

/// Removes `path` (a file or a folder) and returns what it took. Never follows a symlink: a
/// link is removed as a link.
pub(crate) fn remove(path: &Path) -> std::io::Result<Usage> {
    let size = usage(path, &AtomicBool::new(false)).unwrap_or_default();
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Usage::default()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(size)
}

/// Removes everything inside `dir` (keeping `dir` itself) and returns what it took.
pub(crate) fn empty(dir: &Path) -> std::io::Result<Usage> {
    let mut freed = Usage::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(freed),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        freed.add(remove(&entry.path())?);
    }
    Ok(freed)
}
