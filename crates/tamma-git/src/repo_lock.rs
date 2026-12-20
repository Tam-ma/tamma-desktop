//! Repository identity and per-repository mutation locks.
//!
//! The lock key is the **canonical Git common directory**: the main checkout, every linked
//! worktree, and any symlinked or `..`-laden alias of them all resolve to the same key, so
//! same-repository mutations serialize while distinct repositories progress concurrently.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{GitError, Result};
use crate::runner::Git;

/// Stable identity of one repository (shared by all of its worktrees).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoIdentity {
    /// Canonical absolute path of the Git common directory.
    pub common_dir: PathBuf,
    /// First 16 hex digits of SHA-256 over the canonical common dir.
    pub repo_id: String,
    /// Top level of the checkout the caller named (canonical).
    pub toplevel: PathBuf,
}

impl RepoIdentity {
    /// Identifies the repository containing `path` (which must be an absolute directory inside
    /// a non-bare checkout).
    pub fn discover(git: &Git, path: &Path) -> Result<RepoIdentity> {
        Self::discover_with_git_dir(git, path).map(|(repo, _)| repo)
    }

    /// As [`RepoIdentity::discover`], with the canonical Git directory of the checkout itself
    /// (the common dir for a main checkout, `<common>/worktrees/<name>` for a linked one),
    /// read by the same Git call.
    pub fn discover_with_git_dir(git: &Git, path: &Path) -> Result<(RepoIdentity, PathBuf)> {
        let not_repo = |reason: &str| GitError::NotARepository {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        };
        if !path.is_absolute() {
            return Err(not_repo("path must be absolute"));
        }
        let canonical = std::fs::canonicalize(path).map_err(|e| not_repo(&e.to_string()))?;
        if !canonical.is_dir() {
            return Err(not_repo("not a directory"));
        }
        let out = git
            .cmd(&canonical)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
                "--show-toplevel",
                "--absolute-git-dir",
            ])
            .run_allow_fail()?;
        if !out.success() {
            return Err(not_repo("not inside a Git checkout"));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut lines = text.lines();
        let (Some(common), Some(top), Some(dir)) = (lines.next(), lines.next(), lines.next())
        else {
            return Err(not_repo("bare repositories are not supported"));
        };
        let common_dir =
            std::fs::canonicalize(common.trim()).map_err(|e| not_repo(&e.to_string()))?;
        let toplevel =
            tamma_core::paths::canonicalize(top.trim()).map_err(|e| not_repo(&e.to_string()))?;
        let git_dir = std::fs::canonicalize(dir.trim()).map_err(|e| not_repo(&e.to_string()))?;
        Ok((
            RepoIdentity {
                repo_id: repo_id_for(&common_dir),
                common_dir,
                toplevel,
            },
            git_dir,
        ))
    }
}

/// Derives the short repository id from a canonical common dir.
pub fn repo_id_for(common_dir: &Path) -> String {
    let digest = Sha256::digest(common_dir.to_string_lossy().as_bytes());
    hex::encode(digest)[..16].to_owned()
}

/// Blocking per-repository mutex set keyed by canonical common dir.
#[derive(Debug, Clone, Default)]
pub struct RepoLocks {
    inner: Arc<LocksInner>,
}

#[derive(Debug, Default)]
struct LocksInner {
    held: Mutex<HashSet<PathBuf>>,
    released: Condvar,
}

/// Held while mutating one repository; released on drop.
#[derive(Debug)]
pub struct RepoGuard {
    inner: Arc<LocksInner>,
    key: PathBuf,
}

impl RepoLocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Blocks until the repository is free, then holds it.
    pub fn lock(&self, repo: &RepoIdentity) -> RepoGuard {
        let held = self
            .inner
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.lock_with_table(repo, held)
    }

    fn lock_with_table(
        &self,
        repo: &RepoIdentity,
        mut held: std::sync::MutexGuard<'_, HashSet<PathBuf>>,
    ) -> RepoGuard {
        let key = repo.common_dir.clone();
        while held.contains(&key) {
            held = self
                .inner
                .released
                .wait(held)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        held.insert(key.clone());
        RepoGuard {
            inner: self.inner.clone(),
            key,
        }
    }

    /// Acquires without blocking, or `None` when another operation holds the repository.
    pub fn try_lock(&self, repo: &RepoIdentity) -> Option<RepoGuard> {
        let mut held = self
            .inner
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if held.contains(&repo.common_dir) {
            return None;
        }
        held.insert(repo.common_dir.clone());
        Some(RepoGuard {
            inner: self.inner.clone(),
            key: repo.common_dir.clone(),
        })
    }
}

impl Drop for RepoGuard {
    fn drop(&mut self) {
        let mut held = self
            .inner
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        held.remove(&self.key);
        drop(held);
        self.inner.released.notify_all();
    }
}

#[cfg(test)]
#[test]
fn interrupted_lock_table_still_excludes_concurrent_mutations() {
    use std::panic::catch_unwind;
    let dir = tempfile::tempdir().expect("repository folder");
    let repo = RepoIdentity {
        common_dir: dir.path().join(".git"),
        repo_id: "fixture".into(),
        toplevel: dir.path().into(),
    };
    let locks = RepoLocks::new();
    assert!(catch_unwind(|| {
        let _held = locks.inner.held.lock().expect("initial lock");
        panic!("interrupted lock owner");
    })
    .is_err());
    let guard = locks.lock(&repo);
    assert!(locks.try_lock(&repo).is_none());
    drop(guard);
    assert!(locks.try_lock(&repo).is_some());
}

#[cfg(test)]
#[test]
fn a_waiter_on_an_interrupted_table_acquires_only_after_release() {
    let tmp = tempfile::tempdir().expect("fixture");
    let repo = RepoIdentity {
        repo_id: "sample".into(),
        common_dir: tmp.path().into(),
        toplevel: tmp.path().into(),
    };
    let locks = RepoLocks::new();
    let owner = locks.lock(&repo);
    let _ = std::panic::catch_unwind(|| {
        let _guard = locks.inner.held.lock().expect("lock");
        panic!("interrupt");
    });
    std::thread::scope(|scope| {
        let (ready, waiting) = std::sync::mpsc::sync_channel(0);
        let locks = &locks;
        let repo = &repo;
        let worker = scope.spawn(move || {
            let table = locks.inner.held.lock().unwrap_or_else(|e| e.into_inner());
            ready.send(()).expect("waiter ready");
            locks.lock_with_table(repo, table)
        });
        waiting.recv().expect("table acquired");
        drop(owner);
        let next = worker.join().expect("waiter");
        assert!(locks.try_lock(repo).is_none());
        drop(next);
        assert!(locks.try_lock(repo).is_some());
    });
}
