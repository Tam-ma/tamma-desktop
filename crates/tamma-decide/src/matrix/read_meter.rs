//! The file reads and directory listings that the matcher's bounded walkers and git-file parsers
//! make, plus a meter that tests use to count them.
//!
//! Tests that guard a cap ("a 4 MiB `packed-refs` is parsed once per classification", "a 1 MiB
//! `.git/config` is never read", "a repeated `rg` walks the tree once") assert on these counts
//! rather than on elapsed time: a count is the same on a loaded CI runner as on an idle laptop.

use std::path::Path;

#[cfg(any(test, feature = "test-fixtures"))]
use std::{cell::RefCell, path::PathBuf};

/// What the matcher read on this thread while [`measure_reads`] ran.
#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Reads {
    /// Each file read in full, with the bytes it held, in read order.
    pub files_read: Vec<(PathBuf, usize)>,
    /// How many directories a walker or glob expansion listed.
    pub dirs_listed: usize,
    /// How many looks at the disk [`super::host_disk`] took, of any kind, found or not: the
    /// same number on every platform, where the time each takes is not. A canonicalize counts even
    /// when an open [`tamma_core::paths::DiskScope`] answers it from its cache, so for a live
    /// approval, which opens one, this is more than what reaches the disk.
    pub disk_calls: usize,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl Reads {
    /// How many times `path` was read in full.
    pub fn times_read(&self, path: &Path) -> usize {
        self.files_read.iter().filter(|(p, _)| p == path).count()
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
thread_local! {
    static METER: RefCell<Option<Reads>> = const { RefCell::new(None) };
}

/// Runs `f` and returns what the matcher read on this thread meanwhile. Classification runs on
/// the calling thread, so reads by tests running in parallel on other threads are not counted.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn measure_reads<T>(f: impl FnOnce() -> T) -> (T, Reads) {
    let outer = METER.with(|m| m.replace(Some(Reads::default())));
    let out = f();
    let reads = METER.with(|m| m.replace(outer)).unwrap_or_default();
    (out, reads)
}

/// One look at the disk, counted while a test measures.
#[inline]
pub(super) fn count_disk_call() {
    #[cfg(any(test, feature = "test-fixtures"))]
    METER.with(|m| {
        if let Some(r) = m.borrow_mut().as_mut() {
            r.disk_calls += 1;
        }
    });
}

/// `std::fs::read_dir`, counted while a test measures.
pub(super) fn read_dir(path: &Path) -> std::io::Result<std::fs::ReadDir> {
    #[cfg(any(test, feature = "test-fixtures"))]
    METER.with(|m| {
        if let Some(r) = m.borrow_mut().as_mut() {
            r.dirs_listed += 1;
        }
    });
    super::host_disk::read_dir(path)
}

/// `std::fs::read_to_string`, recorded while a test measures.
pub(super) fn read_to_string(path: &Path) -> std::io::Result<String> {
    let content = super::host_disk::read_to_string(path)?;
    #[cfg(any(test, feature = "test-fixtures"))]
    METER.with(|m| {
        if let Some(r) = m.borrow_mut().as_mut() {
            r.files_read.push((path.to_path_buf(), content.len()));
        }
    });
    Ok(content)
}
