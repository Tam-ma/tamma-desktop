//! Single-instance arbitration.
//!
//! The daemon holds an exclusive OS advisory lock (`flock` on Unix, `LockFileEx` on Windows) on
//! `<state root>/daemon.lock` for its whole lifetime. The kernel drops the lock when the process
//! dies — even on `SIGKILL` — so a crashed owner never wedges the next startup. Because the
//! state root is canonicalized first, two processes reaching it through different aliases
//! contend for the same lock. `daemon.pid` carries attach metadata and is only ever written or
//! removed by the lock holder.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tamma_core::{ProtocolVersion, StateRoot};

/// Metadata published by the running instance in `daemon.pid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PidInfo {
    pub pid: u32,
    pub version: String,
    pub protocol: ProtocolVersion,
    pub endpoint: PathBuf,
    pub store_id: String,
    pub started_at: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("another tammad instance holds the state root lock")]
    Held { holder: Option<PidInfo> },
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The held lock. Dropping it explicitly unlocks and closes the lock file;
/// [`InstanceLock::release`] also removes `daemon.pid` first.
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
    pid_path: PathBuf,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Explicitly unlock the open file description before closing the descriptor. On Unix,
        // `close()` alone leaves an `flock` held while any duplicate fd (such as a child process
        // briefly between `fork()` and `execve()` in another thread) still references the same
        // open file description.
        let _ = self.file.unlock();
    }
}

fn open_private(path: &std::path::Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Reads the published metadata, if any.
pub fn read_pid_info(root: &StateRoot) -> Option<PidInfo> {
    let raw = std::fs::read(root.pid_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

impl InstanceLock {
    /// Tries to become the single instance for `root` without blocking.
    pub fn acquire(root: &StateRoot) -> Result<InstanceLock, LockError> {
        let file = open_private(&root.lock_path())?;
        match file.try_lock() {
            Ok(()) => Ok(InstanceLock {
                file,
                pid_path: root.pid_path(),
            }),
            Err(TryLockError::WouldBlock) => Err(LockError::Held {
                holder: read_pid_info(root),
            }),
            Err(TryLockError::Error(e)) => Err(LockError::Io(e)),
        }
    }

    /// Atomically publishes attach metadata (temp file + rename, `0600`).
    pub fn publish(&mut self, info: &PidInfo) -> io::Result<()> {
        let tmp = self.pid_path.with_extension("pid.tmp");
        let write_tmp = (|| -> io::Result<()> {
            let mut f = OpenOptions::new();
            f.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                f.mode(0o600);
            }
            let mut f = f.open(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(info)?)?;
            f.sync_all()
        })();
        if let Err(e) = write_tmp {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, &self.pid_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        // Also record the pid in the lock file for operators using `lsof`/`fuser`.
        if let Err(e) = self
            .file
            .set_len(0)
            .and_then(|()| (&self.file).write_all(format!("{}\n", info.pid).as_bytes()))
        {
            let _ = std::fs::remove_file(&self.pid_path);
            return Err(e);
        }
        Ok(())
    }

    /// Removes `daemon.pid`, then releases the lock.
    pub fn release(self) {
        let _ = std::fs::remove_file(&self.pid_path);
        // `Drop` explicitly unlocks `self.file` before closing it.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_is_held_until_release() {
        let tmp = tempfile::tempdir().unwrap();
        let root = StateRoot::open(tmp.path()).unwrap();
        let mut first = InstanceLock::acquire(&root).unwrap();
        first
            .publish(&PidInfo {
                pid: 42,
                version: "test".into(),
                protocol: tamma_core::PROTOCOL_VERSION,
                endpoint: root.socket_path(),
                store_id: "s".into(),
                started_at: tamma_core::now_rfc3339(),
            })
            .unwrap();
        match InstanceLock::acquire(&root) {
            Err(LockError::Held { holder: Some(info) }) => assert_eq!(info.pid, 42),
            other => panic!("expected Held, got {other:?}"),
        }
        first.release();
        assert!(!root.pid_path().exists());
        InstanceLock::acquire(&root).unwrap();
    }

    /// Dropping an `InstanceLock` without calling `release()` (for example, on a failed
    /// `tammad::start`) must still explicitly unlock the open file description before closing its
    /// descriptor.
    ///
    /// On Unix, a concurrent `fork()`/`posix_spawn()` on another thread duplicates every open
    /// descriptor into the child until `execve()` closes `O_CLOEXEC` descriptors. Because `flock`
    /// attaches to the open file description, closing the parent's fd alone leaves the lock held
    /// until the child finishes `execve()`, causing an immediate retry of `InstanceLock::acquire`
    /// to fail with `LockError::Held { holder: None }`.
    #[test]
    fn drop_releases_lock_even_while_a_duplicate_fd_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let root = StateRoot::open(tmp.path()).unwrap();
        let lock = InstanceLock::acquire(&root).unwrap();
        // Mirrors a child process briefly holding a duplicate fd to the same open file description
        // between `fork()` and `execve()`.
        let duplicate = lock.file.try_clone().unwrap();
        drop(lock);
        let reacquired = InstanceLock::acquire(&root).expect(
            "dropping InstanceLock must explicitly unlock even while a duplicate fd is open",
        );
        drop(duplicate);
        reacquired.release();
    }

    #[test]
    fn failed_publish_removes_temp_file_and_drop_releases_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = StateRoot::open(tmp.path()).unwrap();
        std::fs::create_dir(root.pid_path()).unwrap();
        let mut lock = InstanceLock::acquire(&root).unwrap();
        let err = lock
            .publish(&PidInfo {
                pid: 42,
                version: "test".into(),
                protocol: tamma_core::PROTOCOL_VERSION,
                endpoint: root.socket_path(),
                store_id: "s".into(),
                started_at: tamma_core::now_rfc3339(),
            })
            .unwrap_err();
        assert_ne!(err.kind(), io::ErrorKind::NotFound);
        assert!(!root.pid_path().with_extension("pid.tmp").exists());
        assert!(read_pid_info(&root).is_none());
        let duplicate = lock.file.try_clone().unwrap();
        drop(lock);
        let reacquired = InstanceLock::acquire(&root).unwrap();
        drop(duplicate);
        reacquired.release();
    }
}
