//! Shared lock and post-exit cleanup for Linux bubblewrap mount points.
//!
//! On Linux, `bwrap --tmpfs <missing> --remount-ro <missing>` creates empty mount-point
//! directories on the host filesystem for missing protected entries (`.git`, `.claude`,
//! `.mcp.json`, `.tamma`) inside any writable bind (`run_root` and active `write_roots`).
//!
//! To keep creation blocked during every sandboxed command without leaving stray directories
//! behind afterwards — and without ever `rmdir`ing a mount point while another sandboxed command
//! is still live in the same folder:
//!
//! 1. Before calling `bwrap` (and before `bwrap_args` inspects which paths exist), every Linux
//!    bwrap command takes a `SHARED` flock on `<state_root>/sandbox-mounts/<sha256(real)>.lock`
//!    for each folder where mount points may be created, in sorted order, with `O_CLOEXEC` and
//!    `O_NOFOLLOW`. The sandboxed process never inherits the lock handle.
//! 2. The returned [`MountLease`] holds the `SHARED` locks until `bwrap` itself has been waited
//!    for (never just the inner shell).
//! 3. On drop, [`MountLease`] releases each `SHARED` lock and attempts a non-blocking `EXCLUSIVE`
//!    flock. If acquired, no other sandboxed command is live in that folder, so each of `.git`,
//!    `.claude`, `.mcp.json`, and `.tamma` directly in that folder is removed with `rmdir`
//!    (never recursively) only if it is a real empty directory (not a symlink or file). If
//!    another process holds the lock, nothing is removed; the last one cleans up.
//! 4. [`cleanup_mount_points`] runs the same non-blocking `EXCLUSIVE` cleanup on daemon startup
//!    and at turn end to sweep any leftovers from an earlier crash.
//!
//! macOS and Windows do not create host mount points for missing deny-write paths, so runtime
//! locking and cleanup are active only on Linux bwrap.

use std::path::{Path, PathBuf};

use crate::policy::Policy;
#[cfg(any(target_os = "linux", all(test, unix)))]
use crate::Unavailable;

/// Folder under `<state_root>` holding per-directory mount lock files (mode `0700`).
#[cfg(any(target_os = "linux", all(test, unix)))]
const MOUNT_LOCKS_DIR: &str = "sandbox-mounts";

/// Direct child names that Linux bwrap may materialize as empty mount-point directories.
#[cfg(any(target_os = "linux", all(test, unix)))]
const CLEANUP_NAMES: &[&str] = &[".git", ".claude", ".mcp.json", ".tamma"];

/// Returns the sorted, deduplicated canonical folders where Linux bwrap may create missing
/// `deny_write` mount points for `policy`: `run_root` and every active `write_root` that is
/// mounted writable. Read-only run folders (and inactive write roots under `read_only_run_root`)
/// create no mount points and are omitted.
pub fn mount_lock_folders(policy: &Policy) -> Vec<PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if policy.is_read_only_run_root() {
            return Vec::new();
        }
        let writable = policy.merged_writable_dirs();
        let mut folders: Vec<PathBuf> = Vec::new();
        let mut consider = |dir: &Path| {
            if writable.iter().any(|w| crate::policy::within(dir, w)) {
                folders.push(dir.to_path_buf());
            }
        };
        consider(policy.run_root());
        if let Some(roots) = policy.write_roots() {
            for r in roots {
                consider(r);
            }
        }
        folders.sort();
        folders.dedup();
        folders
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = policy;
        Vec::new()
    }
}

#[cfg(any(target_os = "linux", all(test, unix)))]
#[derive(Debug)]
struct HeldMountLock {
    folder: PathBuf,
    lock_path: PathBuf,
    file: Option<std::fs::File>,
}

/// Keeps the `SHARED` mount-point locks held for the lifetime of a Linux bwrap command, then
/// releases them and attempts non-blocking `EXCLUSIVE` cleanup of empty mount points on drop.
///
/// Always hold this until after the sandboxed child (`bwrap`) has been waited for. On macOS and
/// Windows this is an empty no-op value.
#[derive(Debug)]
#[must_use = "hold MountLease until bwrap has been waited for so mount points stay protected"]
pub struct MountLease {
    #[cfg(any(target_os = "linux", all(test, unix)))]
    held: Vec<HeldMountLock>,
}

impl MountLease {
    pub(crate) fn empty() -> Self {
        Self {
            #[cfg(any(target_os = "linux", all(test, unix)))]
            held: Vec::new(),
        }
    }

    #[cfg(any(target_os = "linux", all(test, unix)))]
    pub(crate) fn acquire(state_root: &Path, folders: &[PathBuf]) -> Result<Self, Unavailable> {
        if folders.is_empty() {
            return Ok(Self::empty());
        }
        let locks_dir = tamma_core::private_dir::ensure_private_dir(state_root, &[MOUNT_LOCKS_DIR])
            .map_err(|_| Unavailable::MountLock)?;
        let mut targets: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(folders.len());
        for f in folders {
            let real = std::fs::canonicalize(f).map_err(|_| Unavailable::PolicyNotExpressible)?;
            let lock_path = lock_path_for(&locks_dir, &real);
            targets.push((lock_path, real));
        }
        // Global deterministic lock order prevents AB/BA deadlocks across concurrent commands.
        targets.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        targets.dedup_by(|a, b| a.0 == b.0);

        let mut held = Vec::with_capacity(targets.len());
        for (lock_path, folder) in targets {
            let file = open_lock_file(&lock_path)?;
            file.lock_shared().map_err(|_| Unavailable::MountLock)?;
            held.push(HeldMountLock {
                folder,
                lock_path,
                file: Some(file),
            });
        }
        Ok(Self { held })
    }
}

#[cfg(any(target_os = "linux", all(test, unix)))]
impl Drop for MountLease {
    fn drop(&mut self) {
        for mut entry in self.held.drain(..) {
            if let Some(file) = entry.file.take() {
                let _ = file.unlock();
                drop(file);
            }
            try_cleanup_with_lock(&entry.folder, &entry.lock_path);
        }
    }
}

/// Attempts non-blocking `EXCLUSIVE` cleanup of any empty `.git`, `.claude`, `.mcp.json`, or
/// `.tamma` mount-point folders left in `folders`.
///
/// Active on Linux only; a no-op on macOS and Windows. Safe to call at daemon startup and when
/// a turn ends: any folder with a live sandboxed command holding a `SHARED` lock is skipped.
pub fn cleanup_mount_points(state_root: &Path, folders: &[PathBuf]) {
    #[cfg(target_os = "linux")]
    cleanup_folders_unix(state_root, folders);
    #[cfg(not(target_os = "linux"))]
    let _ = (state_root, folders);
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn cleanup_folders_unix(state_root: &Path, folders: &[PathBuf]) {
    if folders.is_empty() {
        return;
    }
    let Ok(locks_dir) = tamma_core::private_dir::ensure_private_dir(state_root, &[MOUNT_LOCKS_DIR])
    else {
        return;
    };
    let mut targets: Vec<(PathBuf, PathBuf)> = Vec::new();
    for f in folders {
        if let Ok(real) = std::fs::canonicalize(f) {
            let lock_path = lock_path_for(&locks_dir, &real);
            targets.push((lock_path, real));
        }
    }
    targets.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    targets.dedup_by(|a, b| a.0 == b.0);
    for (lock_path, folder) in targets {
        try_cleanup_with_lock(&folder, &lock_path);
    }
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn lock_path_for(locks_dir: &Path, real_folder: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let hash = tamma_core::paths::sha256_hex(real_folder.as_os_str().as_bytes());
    locks_dir.join(format!("{hash}.lock"))
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn open_lock_file(lock_path: &Path) -> Result<std::fs::File, Unavailable> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(lock_path)
        .map_err(|_| Unavailable::MountLock)?;
    let meta = file.metadata().map_err(|_| Unavailable::MountLock)?;
    if !meta.is_file() {
        return Err(Unavailable::MountLock);
    }
    Ok(file)
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn try_cleanup_with_lock(folder: &Path, lock_path: &Path) {
    let Ok(file) = open_lock_file(lock_path) else {
        return;
    };
    if file.try_lock().is_err() {
        return;
    }
    remove_empty_mount_points(folder);
    let _ = file.unlock();
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn remove_empty_mount_points(folder: &Path) {
    for &name in CLEANUP_NAMES {
        let p = folder.join(name);
        if std::fs::symlink_metadata(&p).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
            let _ = std::fs::remove_dir(&p);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_only_empty_real_mount_dirs_and_respects_shared_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let state = root.join("state");
        let target_dir = root.join("folder");
        let symlink_target = root.join("empty-outside-target");
        for d in [&state, &target_dir, &symlink_target] {
            std::fs::create_dir_all(d).expect("mkdir");
        }

        // 1. All four empty real folders are removed.
        for name in CLEANUP_NAMES {
            std::fs::create_dir(target_dir.join(name)).expect("mkdir mount");
        }
        cleanup_folders_unix(&state, std::slice::from_ref(&target_dir));
        for name in CLEANUP_NAMES {
            assert!(
                !target_dir.join(name).exists(),
                "empty {name} must be removed"
            );
        }

        // 2. Non-empty folder (even with only a hidden file), regular `.mcp.json` file, symlink
        //    `.claude` (plus its empty target), and real `.git` are all preserved untouched.
        std::fs::create_dir(target_dir.join(".tamma")).expect("mkdir .tamma");
        std::fs::write(target_dir.join(".tamma/.hidden"), "keep").expect("write hidden");
        std::fs::write(target_dir.join(".mcp.json"), "{}").expect("write mcp");
        std::os::unix::fs::symlink(&symlink_target, target_dir.join(".claude"))
            .expect("symlink .claude");
        std::fs::create_dir(target_dir.join(".git")).expect("mkdir .git");
        std::fs::write(target_dir.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");

        cleanup_folders_unix(&state, std::slice::from_ref(&target_dir));
        assert!(target_dir.join(".tamma/.hidden").is_file());
        assert_eq!(
            std::fs::read_to_string(target_dir.join(".mcp.json")).unwrap(),
            "{}"
        );
        assert!(std::fs::symlink_metadata(target_dir.join(".claude"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(
            symlink_target.is_dir(),
            "symlink target must never be removed"
        );
        assert!(target_dir.join(".git/HEAD").is_file());

        // 3. While another handle holds a SHARED lock, cleanup does nothing; once released,
        //    the empty real folders are removed.
        let fresh = root.join("fresh");
        std::fs::create_dir_all(&fresh).expect("mkdir fresh");
        for name in CLEANUP_NAMES {
            std::fs::create_dir(fresh.join(name)).expect("mkdir mount");
        }
        let lease = MountLease::acquire(&state, std::slice::from_ref(&fresh)).expect("lease");

        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let fd = lease.held[0].file.as_ref().unwrap().as_raw_fd();
            let flags = nix::fcntl::fcntl(fd, nix::fcntl::FcntlArg::F_GETFD).expect("F_GETFD");
            assert_ne!(
                flags & nix::libc::FD_CLOEXEC,
                0,
                "mount lock FD must be close-on-exec"
            );
        }

        cleanup_folders_unix(&state, std::slice::from_ref(&fresh));
        for name in CLEANUP_NAMES {
            assert!(
                fresh.join(name).is_dir(),
                "{name} must stay while SHARED lock is held"
            );
        }

        // Releasing the last SHARED lock drops it and cleans up immediately.
        drop(lease);
        for name in CLEANUP_NAMES {
            assert!(
                !fresh.join(name).exists(),
                "{name} must be removed once SHARED lock is released"
            );
        }
    }

    #[test]
    fn acquire_fails_closed_when_lock_dir_or_file_is_unusable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let state = root.join("state");
        let folder = root.join("folder");
        std::fs::create_dir_all(&state).expect("mkdir state");
        std::fs::create_dir_all(&folder).expect("mkdir folder");

        // Regular file in place of `<state>/sandbox-mounts`: must fail closed.
        std::fs::write(state.join(MOUNT_LOCKS_DIR), "not-a-dir").expect("file");
        assert_eq!(
            MountLease::acquire(&state, std::slice::from_ref(&folder)).unwrap_err(),
            Unavailable::MountLock
        );
        std::fs::remove_file(state.join(MOUNT_LOCKS_DIR)).expect("rm");

        // Symlink in place of the lock file itself: `O_NOFOLLOW` must fail closed.
        let locks_dir = tamma_core::private_dir::ensure_private_dir(&state, &[MOUNT_LOCKS_DIR])
            .expect("locks_dir");
        let lock_path = lock_path_for(&locks_dir, &folder);
        let decoy = root.join("decoy.lock");
        std::fs::write(&decoy, "").expect("decoy");
        std::os::unix::fs::symlink(&decoy, &lock_path).expect("symlink lock");
        assert_eq!(
            MountLease::acquire(&state, std::slice::from_ref(&folder)).unwrap_err(),
            Unavailable::MountLock
        );
    }
}
