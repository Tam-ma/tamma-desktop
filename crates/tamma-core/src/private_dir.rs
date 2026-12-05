//! Symlink-safe, directory-fd-anchored creation, verification, and recursive removal of private
//! (`0700` on Unix) temporary directories.
//!
//! On Unix, every operation after opening the root directory is anchored to open directory file
//! descriptors (`openat` with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, `mkdirat`,
//! `fchmod`, `fstat`, and recursive `unlinkat`). No path-based `set_permissions` or
//! `remove_dir_all` is ever called on Unix, preventing ancestor-swap TOCTOU races and symlink
//! traversal during both creation and teardown.

use std::io;
use std::path::{Path, PathBuf};

/// Validates a single path component: non-empty, not `.` or `..`, and no separators or NULs.
fn valid_segment(seg: &str) -> bool {
    !seg.is_empty() && seg != "." && seg != ".." && !seg.contains(['/', '\\', '\0'])
}

/// Ensures `root/<segments...>` exists as a chain of real (non-symlink) directories with the final
/// directory owned by the current user and locked to mode `0700` on Unix.
pub fn ensure_private_dir(root: &Path, segments: &[&str]) -> io::Result<PathBuf> {
    if segments.is_empty() || !segments.iter().all(|s| valid_segment(s)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid private directory path segments",
        ));
    }
    #[cfg(unix)]
    {
        unix::ensure_private_dir(root, segments)
    }
    #[cfg(not(unix))]
    {
        non_unix::ensure_private_dir(root, segments)
    }
}

/// Recursively removes `root/<segments...>` without following symlinks at any component.
/// Returns `Ok(())` when `root` or any intermediate/target segment does not exist.
/// Refuses (returning `Err`) if any traversed component is a symlink or not owned by the user.
pub fn remove_private_dir(root: &Path, segments: &[&str]) -> io::Result<()> {
    if segments.is_empty() || !segments.iter().all(|s| valid_segment(s)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid private directory path segments",
        ));
    }
    #[cfg(unix)]
    {
        unix::remove_private_dir(root, segments)
    }
    #[cfg(not(unix))]
    {
        non_unix::remove_private_dir(root, segments)
    }
}

/// Lists UTF-8 entry names directly inside `root/<segments...>` without following symlinks.
/// Returns an empty list if the directory does not exist.
pub fn list_real_child_names(root: &Path, segments: &[&str]) -> io::Result<Vec<String>> {
    if !segments.iter().all(|s| valid_segment(s)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid directory path segments",
        ));
    }
    #[cfg(unix)]
    {
        unix::list_real_child_names(root, segments)
    }
    #[cfg(not(unix))]
    {
        non_unix::list_real_child_names(root, segments)
    }
}

/// An RAII guard for a freshly created private (`0700` on Unix) subdirectory.
///
/// On Unix this holds both the verified open parent directory file descriptor and the open child
/// directory file descriptor (`child_fd`), pinning the child's `(st_dev, st_ino)` so the
/// filesystem cannot recycle it while the guard is alive. `Drop` re-opens the child by name via
/// `openat(parent_fd, name, O_NOFOLLOW | O_DIRECTORY)` and verifies `(st_dev, st_ino)` matches
/// `fstat(&child_fd)` before clearing contents and unlinking.
#[derive(Debug)]
pub struct PrivateDirGuard {
    path: PathBuf,
    #[cfg(unix)]
    parent_fd: Option<rustix::fd::OwnedFd>,
    #[cfg(unix)]
    child_fd: Option<rustix::fd::OwnedFd>,
    #[cfg(not(unix))]
    parent_path: PathBuf,
    name: String,
}

impl PrivateDirGuard {
    /// Creates a brand-new private (`0700` on Unix) child directory `parent/<name>` without
    /// following symlinks, returning a guard that removes it on drop.
    pub fn create_new(parent: &Path, name: &str) -> io::Result<Self> {
        if !valid_segment(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid private subdirectory name",
            ));
        }
        #[cfg(unix)]
        {
            unix::create_guarded_subdir(parent, name)
        }
        #[cfg(not(unix))]
        {
            non_unix::create_guarded_subdir(parent, name)
        }
    }

    /// The canonical path of the guarded private directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateDirGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            if let (Some(parent_fd), Some(child_fd)) = (self.parent_fd.take(), self.child_fd.take())
            {
                use rustix::fd::AsFd as _;
                let _ = unix::remove_pinned_child_dir_at(parent_fd.as_fd(), child_fd, &self.name);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = non_unix::remove_private_dir(&self.parent_path, &[&self.name]);
        }
    }
}

/// Opens `path` read-only without following a final symlink and (on Unix) without blocking on
/// FIFOs, returning an error unless the opened descriptor is a regular file matching `lstat`.
pub fn open_regular_nofollow(path: &Path) -> io::Result<std::fs::File> {
    let link_meta = std::fs::symlink_metadata(path)?;
    if !link_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    let fd_meta = file.metadata()?;
    if !fd_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "opened path is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fd_meta.dev() != link_meta.dev() || fd_meta.ino() != link_meta.ino() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path changed while opening",
            ));
        }
    }
    Ok(file)
}

#[cfg(unix)]
mod unix {
    use super::PrivateDirGuard;
    use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
    use rustix::fs::{
        fchmod, fstat, mkdirat, openat, unlinkat, AtFlags, Dir, FileType, Mode, OFlags, CWD,
    };
    use rustix::io::Errno;
    use rustix::process::geteuid;
    use std::ffi::OsString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path, PathBuf};

    const MAX_REMOVE_DEPTH: usize = 128;

    fn dir_open_flags() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    fn map_open_err(e: Errno) -> io::Error {
        match e {
            Errno::LOOP | Errno::NOTDIR | Errno::ACCESS | Errno::PERM => {
                io::Error::new(io::ErrorKind::PermissionDenied, e)
            }
            _ => io::Error::from(e),
        }
    }

    fn stat_identity(st: &rustix::fs::Stat) -> (u64, u64) {
        #[allow(clippy::unnecessary_cast)]
        (st.st_dev as u64, st.st_ino as u64)
    }

    /// On macOS, `/var` and `/tmp` are OS-level root symlinks to `/private/var` and `/private/tmp`
    /// (`tempfile::tempdir()` returns `/var/folders/...`). Normalizing only these immutable
    /// system prefixes allows component-by-component `O_NOFOLLOW` traversal from `/` without ever
    /// following user-controlled or workspace symlinks.
    fn normalize_root_system_prefix(root: &Path) -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            if let Ok(rest) = root.strip_prefix("/var") {
                return Path::new("/private/var").join(rest);
            }
            if let Ok(rest) = root.strip_prefix("/tmp") {
                return Path::new("/private/tmp").join(rest);
            }
        }
        root.to_path_buf()
    }

    fn verify_owned_dir(fd: BorrowedFd<'_>, require_0700: bool) -> io::Result<rustix::fs::Stat> {
        let st = fstat(fd).map_err(io::Error::from)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private temp handle is not a directory",
            ));
        }
        let euid = geteuid().as_raw();
        if st.st_uid != euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private temp directory is not owned by the current user",
            ));
        }
        if require_0700 && (st.st_mode & 0o777) != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private temp directory does not have 0700 permissions",
            ));
        }
        Ok(st)
    }

    /// Walks `root` component-by-component from `/` (or `.` if relative) using `openat(...,
    /// O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` and `mkdirat` for missing components when
    /// `create_missing` is true. Rejects symlinks and `..` components at every level.
    fn open_root_nofollow(
        root: &Path,
        create_missing: bool,
    ) -> io::Result<Option<(OwnedFd, PathBuf)>> {
        let normalized = normalize_root_system_prefix(root);
        let mut cur = if normalized.is_absolute() {
            openat(CWD, "/", dir_open_flags(), Mode::empty()).map_err(map_open_err)?
        } else {
            openat(CWD, ".", dir_open_flags(), Mode::empty()).map_err(map_open_err)?
        };
        let mut walked = if normalized.is_absolute() {
            PathBuf::from("/")
        } else {
            PathBuf::new()
        };
        let mut saw_component = false;
        for comp in normalized.components() {
            match comp {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir | Component::Prefix(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "private temp root contains disallowed traversal component",
                    ));
                }
                Component::Normal(seg) => {
                    saw_component = true;
                    cur = match openat(cur.as_fd(), seg, dir_open_flags(), Mode::empty()) {
                        Ok(fd) => fd,
                        Err(Errno::NOENT) if !create_missing => return Ok(None),
                        Err(Errno::NOENT) => {
                            match mkdirat(cur.as_fd(), seg, Mode::from_bits_truncate(0o755)) {
                                Ok(()) | Err(Errno::EXIST) => {}
                                Err(e) => return Err(map_open_err(e)),
                            }
                            openat(cur.as_fd(), seg, dir_open_flags(), Mode::empty())
                                .map_err(map_open_err)?
                        }
                        Err(e) => return Err(map_open_err(e)),
                    };
                    walked.push(seg);
                }
            }
        }
        if !saw_component {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "private temp root cannot be filesystem root",
            ));
        }
        verify_owned_dir(cur.as_fd(), false)?;
        Ok(Some((cur, walked)))
    }

    fn open_or_create_intermediate(parent: BorrowedFd<'_>, seg: &str) -> io::Result<OwnedFd> {
        match openat(parent, seg, dir_open_flags(), Mode::empty()) {
            Ok(fd) => {
                verify_owned_dir(fd.as_fd(), false)?;
                Ok(fd)
            }
            Err(Errno::NOENT) => {
                match mkdirat(parent, seg, Mode::from_bits_truncate(0o755)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(map_open_err(e)),
                }
                let fd =
                    openat(parent, seg, dir_open_flags(), Mode::empty()).map_err(map_open_err)?;
                verify_owned_dir(fd.as_fd(), false)?;
                Ok(fd)
            }
            Err(e) => Err(map_open_err(e)),
        }
    }

    fn open_or_create_private_leaf(
        parent: BorrowedFd<'_>,
        seg: &str,
    ) -> io::Result<(OwnedFd, rustix::fs::Stat)> {
        match mkdirat(parent, seg, Mode::from_bits_truncate(0o700)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => return Err(map_open_err(e)),
        }
        let leaf = openat(parent, seg, dir_open_flags(), Mode::empty()).map_err(map_open_err)?;
        // Verify directory + ownership BEFORE fchmod so we never chmod someone else's directory.
        verify_owned_dir(leaf.as_fd(), false)?;
        fchmod(leaf.as_fd(), Mode::from_bits_truncate(0o700)).map_err(map_open_err)?;
        let st = verify_owned_dir(leaf.as_fd(), true)?;
        Ok((leaf, st))
    }

    /// Builds `walked_root/<segments...>` and verifies that `symlink_metadata` matches the exact
    /// `(st_dev, st_ino)` of the already-verified open `leaf_stat` without following symlinks.
    fn verified_walked_path(
        walked_root: &Path,
        segments: &[&str],
        leaf_stat: &rustix::fs::Stat,
    ) -> io::Result<PathBuf> {
        let mut path = walked_root.to_path_buf();
        for seg in segments {
            path.push(seg);
        }
        let meta = std::fs::symlink_metadata(&path)?;
        let (exp_dev, exp_ino) = stat_identity(leaf_stat);
        if !meta.file_type().is_dir() || meta.dev() != exp_dev || meta.ino() != exp_ino {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private temp directory changed during verification",
            ));
        }
        Ok(path)
    }

    pub(super) fn ensure_private_dir(root: &Path, segments: &[&str]) -> io::Result<PathBuf> {
        let Some((mut cur, walked_root)) = open_root_nofollow(root, true)? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "private temp root missing",
            ));
        };
        let (intermediates, last) = segments.split_at(segments.len() - 1);
        for seg in intermediates {
            cur = open_or_create_intermediate(cur.as_fd(), seg)?;
        }
        let (_leaf, leaf_stat) = open_or_create_private_leaf(cur.as_fd(), last[0])?;
        verified_walked_path(&walked_root, segments, &leaf_stat)
    }

    pub(super) fn create_guarded_subdir(parent: &Path, name: &str) -> io::Result<PrivateDirGuard> {
        let Some((parent_fd, walked_parent)) = open_root_nofollow(parent, false)? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "private temp parent does not exist",
            ));
        };
        // Strictly create a brand-new directory: on `EEXIST` return immediately and NEVER remove
        // or touch the pre-existing entry.
        match mkdirat(parent_fd.as_fd(), name, Mode::from_bits_truncate(0o700)) {
            Ok(()) => {}
            Err(Errno::EXIST) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "private subdirectory already exists",
                ));
            }
            Err(e) => return Err(map_open_err(e)),
        }
        let leaf = openat(parent_fd.as_fd(), name, dir_open_flags(), Mode::empty())
            .map_err(map_open_err)?;
        let leaf_stat = match verify_owned_dir(leaf.as_fd(), false)
            .and_then(|_| {
                fchmod(leaf.as_fd(), Mode::from_bits_truncate(0o700)).map_err(map_open_err)
            })
            .and_then(|()| verify_owned_dir(leaf.as_fd(), true))
        {
            Ok(st) => st,
            Err(e) => {
                let _ = remove_pinned_child_dir_at(parent_fd.as_fd(), leaf, name);
                return Err(e);
            }
        };
        let path = match verified_walked_path(&walked_parent, &[name], &leaf_stat) {
            Ok(p) => p,
            Err(e) => {
                let _ = remove_pinned_child_dir_at(parent_fd.as_fd(), leaf, name);
                return Err(e);
            }
        };
        // Keep `leaf` open inside the guard so the OS cannot recycle `(st_dev, st_ino)` before Drop.
        Ok(PrivateDirGuard {
            path,
            parent_fd: Some(parent_fd),
            child_fd: Some(leaf),
            name: name.to_owned(),
        })
    }

    pub(super) fn remove_private_dir(root: &Path, segments: &[&str]) -> io::Result<()> {
        let Some((mut cur, _)) = open_root_nofollow(root, false)? else {
            return Ok(());
        };
        let (intermediates, last) = segments.split_at(segments.len() - 1);
        for seg in intermediates {
            cur = match openat(cur.as_fd(), *seg, dir_open_flags(), Mode::empty()) {
                Ok(fd) => {
                    verify_owned_dir(fd.as_fd(), false)?;
                    fd
                }
                Err(Errno::NOENT) => return Ok(()),
                Err(e) => return Err(map_open_err(e)),
            };
        }
        remove_child_dir_at(cur.as_fd(), last[0])
    }

    pub(super) fn remove_pinned_child_dir_at(
        parent_fd: BorrowedFd<'_>,
        pinned_child_fd: OwnedFd,
        name: &str,
    ) -> io::Result<()> {
        let pinned_st = verify_owned_dir(pinned_child_fd.as_fd(), false)?;
        let expected = stat_identity(&pinned_st);
        let opened = match openat(parent_fd, name, dir_open_flags(), Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(()),
            Err(e) => return Err(map_open_err(e)),
        };
        let opened_st = verify_owned_dir(opened.as_fd(), false)?;
        if stat_identity(&opened_st) != expected {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private temp directory inode changed before removal",
            ));
        }
        drop(opened);
        if (pinned_st.st_mode & 0o700) != 0o700 {
            fchmod(pinned_child_fd.as_fd(), Mode::from_bits_truncate(0o700))
                .map_err(map_open_err)?;
        }
        clear_dir_fd(pinned_child_fd.as_fd(), 0)?;
        drop(pinned_child_fd);
        match unlinkat(parent_fd, name, AtFlags::REMOVEDIR) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(map_open_err(e)),
        }
    }

    fn remove_child_dir_at(parent_fd: BorrowedFd<'_>, name: &str) -> io::Result<()> {
        let child_fd = match openat(parent_fd, name, dir_open_flags(), Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(()),
            Err(e) => return Err(map_open_err(e)),
        };
        let st = verify_owned_dir(child_fd.as_fd(), false)?;
        if (st.st_mode & 0o700) != 0o700 {
            fchmod(child_fd.as_fd(), Mode::from_bits_truncate(0o700)).map_err(map_open_err)?;
        }
        clear_dir_fd(child_fd.as_fd(), 0)?;
        drop(child_fd);
        match unlinkat(parent_fd, name, AtFlags::REMOVEDIR) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(map_open_err(e)),
        }
    }

    fn read_entry_names(dir_fd: BorrowedFd<'_>) -> io::Result<Vec<OsString>> {
        let mut dir = Dir::read_from(dir_fd).map_err(io::Error::from)?;
        let mut names = Vec::new();
        for entry in &mut dir {
            let entry = entry.map_err(io::Error::from)?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            names.push(std::ffi::OsStr::from_bytes(bytes).to_os_string());
        }
        Ok(names)
    }

    fn clear_dir_fd(dir_fd: BorrowedFd<'_>, depth: usize) -> io::Result<()> {
        if depth > MAX_REMOVE_DEPTH {
            return Err(io::Error::other(
                "private temp directory nesting depth exceeded",
            ));
        }
        let entries = read_entry_names(dir_fd)?;
        let euid = geteuid().as_raw();
        for name in entries {
            match openat(dir_fd, &name, dir_open_flags(), Mode::empty()) {
                Ok(sub_fd) => {
                    let st = fstat(sub_fd.as_fd()).map_err(io::Error::from)?;
                    if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "unexpected non-directory handle during temp cleanup",
                        ));
                    }
                    if st.st_uid == euid && (st.st_mode & 0o700) != 0o700 {
                        let _ = fchmod(sub_fd.as_fd(), Mode::from_bits_truncate(0o700));
                    }
                    clear_dir_fd(sub_fd.as_fd(), depth + 1)?;
                    drop(sub_fd);
                    match unlinkat(dir_fd, &name, AtFlags::REMOVEDIR) {
                        Ok(()) | Err(Errno::NOENT) => {}
                        Err(e) => return Err(map_open_err(e)),
                    }
                }
                Err(Errno::NOENT) => {}
                Err(Errno::NOTDIR | Errno::LOOP) => {
                    // Regular file, symlink, socket, fifo: unlink the entry itself (never its target).
                    match unlinkat(dir_fd, &name, AtFlags::empty()) {
                        Ok(()) | Err(Errno::NOENT) => {}
                        Err(e) => return Err(map_open_err(e)),
                    }
                }
                Err(Errno::ACCESS) => {
                    // Could be an unreadable file or chmod-000 entry; try non-dir unlink first.
                    match unlinkat(dir_fd, &name, AtFlags::empty()) {
                        Ok(()) | Err(Errno::NOENT) => {}
                        Err(e) => return Err(map_open_err(e)),
                    }
                }
                Err(e) => return Err(map_open_err(e)),
            }
        }
        Ok(())
    }

    pub(super) fn list_real_child_names(root: &Path, segments: &[&str]) -> io::Result<Vec<String>> {
        let Some((mut cur, _)) = open_root_nofollow(root, false)? else {
            return Ok(Vec::new());
        };
        for seg in segments {
            cur = match openat(cur.as_fd(), *seg, dir_open_flags(), Mode::empty()) {
                Ok(fd) => {
                    verify_owned_dir(fd.as_fd(), false)?;
                    fd
                }
                Err(Errno::NOENT) => return Ok(Vec::new()),
                Err(e) => return Err(map_open_err(e)),
            };
        }
        let raw = read_entry_names(cur.as_fd())?;
        Ok(raw
            .into_iter()
            .filter_map(|os| os.into_string().ok())
            .collect())
    }
}

#[cfg(not(unix))]
mod non_unix {
    use super::PrivateDirGuard;
    use std::io;
    use std::path::{Path, PathBuf};

    fn ensure_real_root(root: &Path) -> io::Result<PathBuf> {
        match std::fs::symlink_metadata(root) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "private temp root is not a real directory",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::create_dir_all(root)?,
            Err(e) => return Err(e),
        }
        crate::paths::canonicalize(root)
    }

    fn existing_real_root(root: &Path) -> Option<PathBuf> {
        let meta = std::fs::symlink_metadata(root).ok()?;
        if !meta.file_type().is_dir() {
            return None;
        }
        crate::paths::canonicalize(root).ok()
    }

    fn ensure_real_child(parent_canon: &Path, seg: &str, must_be_new: bool) -> io::Result<PathBuf> {
        let dir = parent_canon.join(seg);
        if must_be_new {
            std::fs::DirBuilder::new().create(&dir)?;
        } else {
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.file_type().is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "private temp path component is not a real directory",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    std::fs::DirBuilder::new().create(&dir)?;
                }
                Err(e) => return Err(e),
            }
        }
        let canon = crate::paths::canonicalize(&dir)?;
        if canon != dir {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private temp path resolved outside parent directory",
            ));
        }
        Ok(canon)
    }

    fn existing_real_child(parent_canon: &Path, seg: &str) -> io::Result<Option<PathBuf>> {
        let dir = parent_canon.join(seg);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_dir() => {
                let canon = crate::paths::canonicalize(&dir)?;
                if canon != dir {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "private temp path resolved outside parent directory",
                    ));
                }
                Ok(Some(canon))
            }
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "private temp path component is not a real directory",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(super) fn ensure_private_dir(root: &Path, segments: &[&str]) -> io::Result<PathBuf> {
        let mut cur = ensure_real_root(root)?;
        for seg in segments {
            cur = ensure_real_child(&cur, seg, false)?;
        }
        Ok(cur)
    }

    pub(super) fn create_guarded_subdir(parent: &Path, name: &str) -> io::Result<PrivateDirGuard> {
        let Some(parent_canon) = existing_real_root(parent) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "private temp parent does not exist",
            ));
        };
        let path = ensure_real_child(&parent_canon, name, true)?;
        Ok(PrivateDirGuard {
            path,
            parent_path: parent_canon,
            name: name.to_owned(),
        })
    }

    pub(super) fn remove_private_dir(root: &Path, segments: &[&str]) -> io::Result<()> {
        let Some(mut cur) = existing_real_root(root) else {
            return Ok(());
        };
        for seg in segments {
            let Some(next) = existing_real_child(&cur, seg)? else {
                return Ok(());
            };
            cur = next;
        }
        std::fs::remove_dir_all(&cur)
    }

    pub(super) fn list_real_child_names(root: &Path, segments: &[&str]) -> io::Result<Vec<String>> {
        let Some(mut cur) = existing_real_root(root) else {
            return Ok(Vec::new());
        };
        for seg in segments {
            let Some(next) = existing_real_child(&cur, seg)? else {
                return Ok(Vec::new());
            };
            cur = next;
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&cur)?.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                out.push(name);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_list_guard_and_remove_work_cross_platform_and_reject_invalid_segments() {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(tmp.path()).unwrap().join("root");

        assert!(ensure_private_dir(&root, &[]).is_err());
        assert!(ensure_private_dir(&root, &["../escape"]).is_err());
        assert!(ensure_private_dir(&root, &["a/b"]).is_err());

        let dir = ensure_private_dir(&root, &["scratch", "wt-1"]).unwrap();
        assert!(dir.is_dir());
        assert_eq!(
            list_real_child_names(&root, &["scratch"]).unwrap(),
            vec!["wt-1".to_owned()]
        );

        let guard = PrivateDirGuard::create_new(&dir, "turn-1").unwrap();
        let turn_path = guard.path().to_path_buf();
        std::fs::write(turn_path.join("note.txt"), "hi").unwrap();
        // Existing name must fail without deleting `turn-1`.
        assert_eq!(
            PrivateDirGuard::create_new(&dir, "turn-1")
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(turn_path.join("note.txt").is_file());
        drop(guard);
        assert!(!turn_path.exists());

        remove_private_dir(&root, &["scratch", "wt-1"]).unwrap();
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn fd_anchored_create_verify_and_remove_reject_symlinks_and_preserve_external_targets() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(tmp.path()).unwrap().join("root");
        let outside = crate::paths::canonicalize(tmp.path())
            .unwrap()
            .join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(outside.join("target")).unwrap();
        std::fs::write(outside.join("target/precious.txt"), "keep").unwrap();

        // Symlinked intermediate ancestor: both create and remove must fail closed without
        // touching `outside/target`.
        std::os::unix::fs::symlink(&outside, root.join("scratch")).unwrap();
        assert!(ensure_private_dir(&root, &["scratch", "target"]).is_err());
        assert!(remove_private_dir(&root, &["scratch", "target"]).is_err());
        assert!(outside.join("target/precious.txt").is_file());
        std::fs::remove_file(root.join("scratch")).unwrap();

        // Real private dir: created 0700, lax permissions tightened on reuse, nested files and
        // inner symlinks removed without touching symlink targets outside the dir.
        let dir = ensure_private_dir(&root, &["scratch", "wt-1"]).unwrap();
        let mode = std::fs::symlink_metadata(&dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            ensure_private_dir(&root, &["scratch", "wt-1"]).unwrap(),
            dir
        );
        let mode = std::fs::symlink_metadata(&dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);

        // Create nested read-only dir and an inner symlink pointing to `outside/target`.
        std::fs::create_dir_all(dir.join("nested/sub")).unwrap();
        std::fs::write(dir.join("nested/sub/a.txt"), "a").unwrap();
        std::os::unix::fs::symlink(outside.join("target"), dir.join("nested/link_out")).unwrap();
        std::fs::set_permissions(
            dir.join("nested/sub"),
            std::fs::Permissions::from_mode(0o500),
        )
        .unwrap();

        remove_private_dir(&root, &["scratch", "wt-1"]).unwrap();
        assert!(!dir.exists());
        assert!(
            outside.join("target/precious.txt").is_file(),
            "recursive fd-anchored removal must unlink inner symlinks, never their targets"
        );
    }

    #[cfg(unix)]
    #[test]
    fn guarded_subdir_removes_via_parent_fd_even_if_ancestor_path_is_swapped() {
        let tmp = tempfile::tempdir().unwrap();
        let base = crate::paths::canonicalize(tmp.path()).unwrap();
        let scratch = base.join("scratch");
        let decoy = base.join("decoy");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::create_dir_all(&decoy).unwrap();

        let guard = PrivateDirGuard::create_new(&scratch, "turn-1").unwrap();
        let turn_path = guard.path().to_path_buf();
        std::fs::write(turn_path.join("log.txt"), "hello").unwrap();

        // Concurrently swap `scratch` for a symlink to `decoy` containing a same-named `turn-1`
        // directory: `Drop` MUST remove the original `turn-1` via its held parent fd and MUST NOT
        // touch `decoy/turn-1`!
        let moved_scratch = base.join("scratch-moved");
        std::fs::rename(&scratch, &moved_scratch).unwrap();
        std::fs::create_dir_all(decoy.join("turn-1")).unwrap();
        std::fs::write(decoy.join("turn-1/keep.txt"), "safe").unwrap();
        std::os::unix::fs::symlink(&decoy, &scratch).unwrap();

        drop(guard);

        assert!(
            !moved_scratch.join("turn-1").exists(),
            "guard must remove original subdir via open parent fd"
        );
        assert!(
            decoy.join("turn-1/keep.txt").is_file(),
            "guard must never follow swapped ancestor symlink into decoy"
        );
    }

    #[cfg(unix)]
    #[test]
    fn root_traversal_rejects_symlinked_intermediate_ancestor_and_guard_protects_existing_and_replaced_inodes(
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let base = crate::paths::canonicalize(tmp.path()).unwrap();
        let real_target = base.join("real_target");
        std::fs::create_dir_all(real_target.join("ws/scratch/wt-1")).unwrap();
        std::fs::write(real_target.join("ws/scratch/wt-1/keep.txt"), "precious").unwrap();

        // Intermediate symlink INSIDE the configured root path (`base/link_ancestor/ws`) must be
        // rejected on both create and remove without touching `real_target`.
        std::os::unix::fs::symlink(&real_target, base.join("link_ancestor")).unwrap();
        let symlinked_root = base.join("link_ancestor/ws");
        assert!(ensure_private_dir(&symlinked_root, &["scratch", "wt-2"]).is_err());
        assert!(remove_private_dir(&symlinked_root, &["scratch", "wt-1"]).is_err());
        assert!(
            real_target.join("ws/scratch/wt-1/keep.txt").is_file(),
            "component-by-component root traversal must refuse symlinked intermediate ancestors"
        );

        // EEXIST on `PrivateDirGuard::create_new` MUST NOT delete the pre-existing directory!
        let scratch = base.join("scratch_guard");
        std::fs::create_dir_all(scratch.join("existing")).unwrap();
        std::fs::write(scratch.join("existing/keep.txt"), "must survive").unwrap();
        let err = PrivateDirGuard::create_new(&scratch, "existing").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            scratch.join("existing/keep.txt").is_file(),
            "EEXIST in PrivateDirGuard::create_new must never delete existing directory"
        );

        // If a guarded subdir is removed and replaced with a new directory (different inode) at
        // the same name before Drop, `PrivateDirGuard::drop` MUST NOT delete the replacement!
        let guard = PrivateDirGuard::create_new(&scratch, "turn-swap").unwrap();
        let p = guard.path().to_path_buf();
        std::fs::remove_dir(&p).unwrap();
        std::fs::create_dir(&p).unwrap();
        std::fs::write(p.join("replacement.txt"), "new owner").unwrap();
        drop(guard);
        assert!(
            p.join("replacement.txt").is_file(),
            "PrivateDirGuard::drop must verify (st_dev, st_ino) and never delete a replaced dir"
        );
    }
}
