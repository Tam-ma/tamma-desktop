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

use super::ClearAct;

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
    #[cfg(windows)]
    {
        meta.len()
    }
}

/// The identity of a file with more than one hard link (device and inode), so the walk counts
/// it once. `None` for a file with a single link.
#[cfg(unix)]
fn inode(meta: &std::fs::Metadata, _path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    (meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

/// The same on Windows, where the link count and file index come from the file's handle:
/// (volume serial, file index).
#[cfg(windows)]
fn inode(_meta: &std::fs::Metadata, path: &Path) -> Option<(u64, u64)> {
    win::file_id(path)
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
    let mut count = |meta: &std::fs::Metadata, path: &Path, total: &mut Usage| {
        if inode(meta, path).is_some_and(|key| !seen.insert(key)) {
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
            Ok(meta) => count(&meta, path, &mut total),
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
                count(&meta, &entry.path(), &mut total);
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
    let parts: Option<Vec<_>> = rest_below(root, path).and_then(|rest| {
        rest.map(|c| match c {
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

/// What follows `root` in `path`, compared the way the system names folders. The state root is
/// canonical, which on Windows is the `\\?\C:\…` form, while paths other stores hand back
/// (a worktree's setup log) may use the plain `C:\…` form: both are simplified first. Windows
/// names also match whatever their case.
fn rest_below<'a>(root: &Path, path: &'a Path) -> Option<std::path::Components<'a>> {
    let mut rest = tamma_core::paths::simplified(path).components();
    for want in tamma_core::paths::simplified(root).components() {
        if !same_name(want.as_os_str(), rest.next()?.as_os_str()) {
            return None;
        }
    }
    Some(rest)
}

#[cfg(unix)]
fn same_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    a == b
}

#[cfg(windows)]
fn same_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    a == b || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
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
/// This gives a clear refusal up front; the removal itself also goes through held folder
/// handles that refuse links ([`at`]), so a swap after this check can't redirect it.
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

/// A removal that failed part way: what it freed before the failure, and the first failure.
#[derive(Debug)]
pub(crate) struct Partial {
    pub freed: Usage,
    pub error: std::io::Error,
}

/// Measures `path`, runs `remove`, and reports what went: everything on success, and on a
/// failure what is no longer there.
fn removing(path: &Path, remove: impl FnOnce() -> std::io::Result<()>) -> Result<Usage, Partial> {
    let before = usage(path, &AtomicBool::new(false)).unwrap_or_default();
    remove().map(|()| before).map_err(|error| Partial {
        freed: gone_since(path, before),
        error,
    })
}

/// What is no longer at `path` of the `before` measured there: what a removal that failed
/// still freed.
pub(crate) fn gone_since(path: &Path, before: Usage) -> Usage {
    let after = usage(path, &AtomicBool::new(false)).unwrap_or_default();
    Usage {
        bytes: before.bytes.saturating_sub(after.bytes),
        files: before.files.saturating_sub(after.files),
    }
}

fn refused_whole(error: std::io::Error) -> Partial {
    Partial {
        freed: Usage::default(),
        error,
    }
}

/// Records `out`, what clearing `path` did, as one act event.
fn recorded(
    act: &ClearAct,
    op: &str,
    root: &Path,
    path: &Path,
    out: Result<Usage, Partial>,
) -> Result<Usage, Partial> {
    match &out {
        Ok(usage) => act.record_cleared(op, root, path, *usage, true),
        Err(part) => act.record_cleared(op, root, path, part.freed, false),
    }
    out
}

/// Removes `path` (a file or a folder under `root`), records it through `act`, and returns what
/// it took. Never follows a symlink: a link is removed as a link, and a link among the folders
/// above it refuses. A failure inside a folder doesn't stop the rest of it.
pub(crate) fn remove_item(root: &Path, path: &Path, act: &ClearAct) -> Result<Usage, Partial> {
    let out = check_inside(root, path, false)
        .map_err(refused_whole)
        .and_then(|()| removing(path, || at::remove_item(root, path)));
    recorded(act, "removed", root, path, out)
}

/// Removes everything inside `dir` (a real folder under `root`, kept itself), records it
/// through `act`, and returns what it took.
pub(crate) fn empty_folder(root: &Path, dir: &Path, act: &ClearAct) -> Result<Usage, Partial> {
    let out = check_inside(root, dir, true)
        .map_err(refused_whole)
        .and_then(|()| removing(dir, || at::empty_folder(root, dir)));
    recorded(act, "emptied", root, dir, out)
}

/// Empties a file under `root` in place (its writer keeps appending), records it through
/// `act`, and returns what it took. The file itself must not be a link either.
pub(crate) fn truncate_log(root: &Path, path: &Path, act: &ClearAct) -> Result<Usage, Partial> {
    let out = check_inside(root, path, false)
        .map_err(refused_whole)
        .and_then(|()| removing(path, || at::truncate_log(root, path)));
    recorded(act, "truncated", root, path, out)
}

/// Keeps the first failure of several.
fn first_error(first: &mut Option<std::io::Error>, result: std::io::Result<()>) {
    if let Err(e) = result {
        first.get_or_insert(e);
    }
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
        let flags = if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
            empty_fd(&rfs::openat(dir, name, DIR, Mode::empty())?)?;
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        match rfs::unlinkat(dir, name, flags) {
            // Gone already (removed by someone else meanwhile): nothing left to do.
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn empty_fd(dir: &OwnedFd) -> std::io::Result<()> {
        let mut names: Vec<CString> = Vec::new();
        for entry in rfs::Dir::read_from(dir)? {
            let name = entry?.file_name().to_owned();
            if name.as_bytes() != b"." && name.as_bytes() != b".." {
                names.push(name);
            }
        }
        // One entry that can't go doesn't keep the others: the first failure is returned once
        // every entry has been tried.
        let mut first = None;
        for name in names {
            use std::os::unix::ffi::OsStrExt;
            super::first_error(
                &mut first,
                remove_in(dir, OsStr::from_bytes(name.as_bytes())),
            );
        }
        first.map_or(Ok(()), Err)
    }

    pub(super) fn remove_item(root: &Path, path: &Path) -> std::io::Result<()> {
        let (above, name) = super::parts_below(root, path)?;
        match open_below(root, &above)? {
            Some(parent) => remove_in(&parent, name),
            None => Ok(()),
        }
    }

    pub(super) fn empty_folder(root: &Path, dir: &Path) -> std::io::Result<()> {
        let (mut parts, name) = super::parts_below(root, dir)?;
        parts.push(name);
        match open_below(root, &parts)? {
            Some(fd) => empty_fd(&fd),
            None => Ok(()),
        }
    }

    pub(super) fn truncate_log(root: &Path, path: &Path) -> std::io::Result<()> {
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

/// Removal on Windows, through held folders. Every folder from `root` down to the target is
/// opened and held, with reading shared but not writing or deleting, so while the clear runs
/// none of them can be renamed, removed, or turned into a junction. Each is opened as itself
/// (`FILE_FLAG_OPEN_REPARSE_POINT`) and refused when it is a link or junction. Inside, every
/// folder is held the same way while it is emptied; a link or junction found inside is removed
/// as itself and never entered.
#[cfg(windows)]
mod at {
    use std::fs::File;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    use super::win::{DIRECTORY, OPEN_AS_ITSELF, REPARSE_POINT};

    /// Reading may be shared; writing and deleting may not.
    const SHARE_READ: u32 = 0x1;

    fn is_link(attrs: u32) -> bool {
        attrs & REPARSE_POINT != 0
    }

    /// Holds the folder at `path`. `None` when it is missing; refused when it is a link, a
    /// junction or a file. `follow` opens what a link points at (only for `root`, which the
    /// person may have placed behind a link).
    fn hold(path: &Path, follow: bool) -> std::io::Result<Option<File>> {
        let flags = if follow {
            super::win::BACKUP_SEMANTICS
        } else {
            OPEN_AS_ITSELF
        };
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .custom_flags(flags)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let attrs = file.metadata()?.file_attributes();
        if is_link(attrs) || attrs & DIRECTORY == 0 {
            return Err(super::refused(
                path,
                "a folder on the way is a link or a file",
            ));
        }
        Ok(Some(file))
    }

    /// Holds `root` and each of `parts` below it, in order. `None` when a part is missing.
    pub(super) fn hold_below(
        root: &Path,
        parts: &[&std::ffi::OsStr],
    ) -> std::io::Result<Option<Vec<File>>> {
        let Some(first) = hold(root, true)? else {
            return Ok(None);
        };
        let mut held = vec![first];
        let mut at = root.to_path_buf();
        for part in parts {
            at.push(part);
            match hold(&at, false)? {
                Some(f) => held.push(f),
                None => return Ok(None),
            }
        }
        Ok(Some(held))
    }

    /// A removal that found its entry already gone (someone else removed it meanwhile) has
    /// nothing left to do.
    fn gone(result: std::io::Result<()>) -> std::io::Result<()> {
        match result {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// A folder being removed: held while its entries go, then let go and removed itself.
    struct Open {
        path: PathBuf,
        _held: File,
        entries: std::vec::IntoIter<PathBuf>,
    }

    /// Removes `path` with every folder above it held: a link or junction as itself, a file
    /// directly, and a folder by holding it, removing each entry the same way (depth first,
    /// without recursion), then letting it go and removing it. One entry that can't go doesn't
    /// keep the others: the first failure is returned once every entry has been tried.
    pub(super) fn remove_item(root: &Path, path: &Path) -> std::io::Result<()> {
        let (above, _) = super::parts_below(root, path)?;
        let Some(_above) = hold_below(root, &above)? else {
            return Ok(());
        };
        let mut first = None;
        let mut open: Vec<Open> = Vec::new();
        let mut next = Some(path.to_path_buf());
        loop {
            if let Some(entry) = next.take() {
                match std::fs::symlink_metadata(&entry) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => super::first_error(&mut first, Err(e)),
                    Ok(meta) => {
                        let attrs = meta.file_attributes();
                        let folder = attrs & DIRECTORY != 0;
                        if is_link(attrs) && folder {
                            super::first_error(&mut first, gone(std::fs::remove_dir(&entry)));
                        } else if !folder {
                            super::first_error(&mut first, gone(std::fs::remove_file(&entry)));
                        } else {
                            let held = hold(&entry, false).and_then(|held| {
                                held.map(|h| Ok((h, listed(&entry)?))).transpose()
                            });
                            match held {
                                Ok(Some((held, entries))) => open.push(Open {
                                    path: entry,
                                    _held: held,
                                    entries: entries.into_iter(),
                                }),
                                Ok(None) => {}
                                Err(e) => super::first_error(&mut first, Err(e)),
                            }
                        }
                    }
                }
            }
            let Some(top) = open.last_mut() else { break };
            match top.entries.next() {
                Some(entry) => next = Some(entry),
                None => {
                    let done = open.pop().expect("an open folder");
                    let folder = done.path.clone();
                    drop(done);
                    super::first_error(&mut first, gone(std::fs::remove_dir(&folder)));
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// The entries of the folder `dir`.
    fn listed(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
        std::fs::read_dir(dir)?
            .map(|e| e.map(|e| e.path()))
            .collect()
    }

    /// Removes everything in `dir`, held with every folder above it, each entry as [`remove_item`]
    /// does. One entry that can't go doesn't keep the others.
    pub(super) fn empty_folder(root: &Path, dir: &Path) -> std::io::Result<()> {
        let (mut parts, name) = super::parts_below(root, dir)?;
        parts.push(name);
        let Some(_held) = hold_below(root, &parts)? else {
            return Ok(());
        };
        let mut first = None;
        for entry in listed(dir)? {
            super::first_error(&mut first, remove_item(root, &entry));
        }
        first.map_or(Ok(()), Err)
    }

    pub(super) fn truncate_log(root: &Path, path: &Path) -> std::io::Result<()> {
        let (above, _) = super::parts_below(root, path)?;
        let Some(_held) = hold_below(root, &above)? else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        let file = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(OPEN_AS_ITSELF)
            .open(path)?;
        if is_link(file.metadata()?.file_attributes()) {
            return Err(super::refused(path, "a link"));
        }
        file.set_len(0)
    }
}

/// The Windows calls the walk needs: flags, and a file's identity from its handle.
#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    /// Opens folders as well as files.
    pub(super) const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    /// Opens a link or junction as itself, never what it points at.
    pub(super) const OPEN_AS_ITSELF: u32 = BACKUP_SEMANTICS | 0x0020_0000;
    pub(super) const DIRECTORY: u32 = 0x10;
    pub(super) const REPARSE_POINT: u32 = 0x400;

    /// `(volume serial, file index)` of a file with more than one hard link.
    pub(super) fn file_id(path: &Path) -> Option<(u64, u64)> {
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(0x7)
            .custom_flags(OPEN_AS_ITSELF)
            .open(path)
            .ok()?;
        // SAFETY: an all-zero `BY_HANDLE_FILE_INFORMATION` is a valid value of a plain C struct.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open for the whole call (`file` lives to the end of this
        // function) and `info` is a valid, writable struct of the expected type.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        (ok != 0 && info.nNumberOfLinks > 1).then(|| {
            (
                u64::from(info.dwVolumeSerialNumber),
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            )
        })
    }
}

/// Whether a path lies inside the root, however the two are spelled.
#[cfg(test)]
mod inside_tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::parts_below;

    fn below<'a>(root: &str, path: &'a str) -> Option<(Vec<&'a OsStr>, &'a OsStr)> {
        parts_below(Path::new(root), Path::new(path)).ok()
    }

    #[test]
    fn spellings_of_the_same_folder_match() {
        let want = Some((vec![OsStr::new("logs")], OsStr::new("old")));
        assert_eq!(below("/r/state", "/r/state/logs/old"), want);
        // A trailing separator, doubled separators and `.` steps name the same folders.
        assert_eq!(below("/r/state/", "/r//state/./logs/old"), want);
        // The root itself, a sibling sharing its prefix, and a step back up are not inside.
        assert_eq!(below("/r/state", "/r/state"), None);
        assert_eq!(below("/r/state", "/r/stateful/x"), None);
        assert_eq!(below("/r/state", "/r/state/../x"), None);
    }

    /// Windows: the canonical `\\?\` form against the plain one, either way round, and names
    /// that differ only in case.
    #[cfg(windows)]
    #[test]
    fn windows_spellings_of_the_same_folder_match() {
        let want = Some((vec![OsStr::new("logs")], OsStr::new("old")));
        assert_eq!(below(r"\\?\C:\r\state", r"C:\r\state\logs\old"), want);
        assert_eq!(below(r"C:\r\state", r"\\?\C:\r\state\logs\old"), want);
        assert_eq!(below(r"C:\R\State", r"c:\r\state\logs\old"), want);
        assert_eq!(below(r"C:\r\state", "C:/r/state/logs/old"), want);
        assert_eq!(below(r"C:\r\state", r"D:\r\state\logs\old"), None);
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
        assert!(at::remove_item(&root, &root.join("link/sub")).is_err());
        assert!(at::empty_folder(&root, &root.join("link/sub")).is_err());
        assert!(at::empty_folder(&root, &root.join("link")).is_err());
        assert!(at::truncate_log(&root, &root.join("log")).is_err());
        assert!(at::truncate_log(&root, &root.join("link/log")).is_err());
        kept(&outside);

        // A link that is itself the thing to go is removed as a link; its target stays.
        at::remove_item(&root, &root.join("link")).unwrap();
        assert!(std::fs::symlink_metadata(root.join("link")).is_err());
        kept(&outside);

        // Real folders go, nested ones included, and an emptied folder stays.
        at::empty_folder(&root, &root.join("real")).unwrap();
        assert!(root.join("real").is_dir() && !root.join("real/sub").exists());
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        at::remove_item(&root, &root.join("real")).unwrap();
        assert!(!root.join("real").exists());
    }

    #[test]
    fn missing_parents_clear_nothing_and_unreadable_ones_refuse() {
        let (_dir, root, _outside) = tree();
        at::remove_item(&root, &root.join("gone/deeper")).unwrap();
        at::empty_folder(&root, &root.join("gone/deeper")).unwrap();
        assert_eq!(
            at::truncate_log(&root, &root.join("gone/x"))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        // A folder that can be listed but not searched: its entries can't be looked at.
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("f"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o400)).unwrap();
        let err = at::remove_item(&root, &locked.join("f"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            err.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(locked.join("f").exists());
    }
}

/// The same guarantees on Windows, with junctions (which need no special rights to make).
#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    use super::{at, check_inside};

    /// `cmd` reads a `/` as the start of a switch, so both paths go in with `\\` only.
    fn junction(link: &Path, target: &Path) {
        let backslashed = |p: &Path| p.display().to_string().replace('/', "\\");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(backslashed(link))
            .arg(backslashed(target))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        // A junction, not a copy: it reads as a link.
        assert!(std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    fn tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        std::fs::write(root.join("real/sub/f"), b"x").unwrap();
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::write(outside.join("sub/f"), b"keep").unwrap();
        std::fs::write(outside.join("log"), b"keep").unwrap();
        junction(&root.join("link"), &outside);
        (dir, root, outside)
    }

    fn kept(outside: &Path) {
        assert_eq!(std::fs::read(outside.join("sub/f")).unwrap(), b"keep");
        assert_eq!(std::fs::read(outside.join("log")).unwrap(), b"keep");
    }

    #[test]
    fn a_clear_never_reaches_through_a_junction() {
        let (_dir, root, outside) = tree();
        assert!(check_inside(&root, &root.join("link/sub"), false).is_err());
        assert!(check_inside(&root, &root.join("link"), true).is_err());
        // The removal itself refuses too, as if the junction appeared after the check.
        assert!(at::remove_item(&root, &root.join("link/sub")).is_err());
        assert!(at::empty_folder(&root, &root.join("link/sub")).is_err());
        assert!(at::empty_folder(&root, &root.join("link")).is_err());
        assert!(at::truncate_log(&root, &root.join("link/log")).is_err());
        kept(&outside);

        // A junction inside a folder being removed goes as itself; what it points at stays.
        junction(&root.join("real").join("inner"), &outside);
        at::remove_item(&root, &root.join("real")).unwrap();
        assert!(std::fs::symlink_metadata(root.join("real")).is_err());
        kept(&outside);

        // A junction that is itself the thing to go is removed as itself.
        at::remove_item(&root, &root.join("link")).unwrap();
        assert!(std::fs::symlink_metadata(root.join("link")).is_err());
        kept(&outside);
    }

    #[test]
    fn a_held_folder_cannot_be_moved_or_replaced_during_a_clear() {
        let (_dir, root, _outside) = tree();
        let held = at::hold_below(&root, &[OsStr::new("real")])
            .unwrap()
            .unwrap();
        assert!(std::fs::rename(root.join("real"), root.join("moved")).is_err());
        assert!(std::fs::remove_dir_all(root.join("real")).is_err());
        drop(held);
        std::fs::rename(root.join("real"), root.join("moved")).unwrap();
        // A missing folder on the way holds nothing and clears nothing.
        assert!(at::hold_below(&root, &[OsStr::new("gone")])
            .unwrap()
            .is_none());
        at::remove_item(&root, &root.join("gone/x")).unwrap();
    }
}
