//! Durable worktree and checkpoint registry.
//!
//! The registry is a single JSON manifest under `TAMMA_HOME/worktrees/registry.json`, rewritten
//! atomically (write temp → fsync → rename) on every mutation. An intent row (`pending`) is
//! persisted **before** any Git I/O so that a crash between `git worktree add` and the
//! registry/event transaction can be reconciled on restart (see [`crate::reconcile`]).
//!
//! Git stays authoritative for checkout registration; the manifest records ownership and the
//! daemon's view (requested ref, resolved OID, generation fence, checkpoints).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::checkpoint::TurnCheckpoint;
use crate::error::{GitError, Result};

const MANIFEST_VERSION: u32 = 1;

/// Ownership lifecycle of a managed worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    /// Intent persisted; Git checkout may or may not exist yet.
    Pending,
    /// Registered with Git at the expected path, branch and base.
    Active,
    /// Something exists at the reserved path that the daemon cannot prove it owns. Preserved.
    Orphaned,
    /// Recorded as active but Git no longer lists the checkout. Preserved for inspection.
    Missing,
}

impl Ownership {
    pub fn as_str(self) -> &'static str {
        match self {
            Ownership::Pending => "pending",
            Ownership::Active => "active",
            Ownership::Orphaned => "orphaned",
            Ownership::Missing => "missing",
        }
    }
}

/// How the checkout's HEAD is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutMode {
    /// A reserved managed branch `tamma/<workflow-id>` created at the resolved OID.
    #[default]
    Branch,
    /// Detached HEAD at the resolved OID.
    Detached,
}

/// On-disk directory identity pinned at worktree registration so replacing a recorded path
/// with a symlink or a different directory fails closed before Git is queried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirPin {
    /// Canonical, symlink-free path captured at registration.
    pub path: PathBuf,
    /// Unix device id (`st_dev`), pinned when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<u64>,
    /// Unix inode number (`st_ino`), pinned when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ino: Option<u64>,
}

impl DirPin {
    /// Captures the canonical, symlink-free directory identity of `path`, or `None` if `path`
    /// cannot be canonicalized to an existing non-symlink directory.
    pub fn capture(path: &Path) -> Option<Self> {
        let canon = tamma_core::paths::canonicalize(path).ok()?;
        if !has_no_symlink_components(&canon) {
            return None;
        }
        let meta = std::fs::symlink_metadata(&canon).ok()?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return None;
        }
        let (dev, ino) = dir_dev_ino(&meta);
        Some(Self {
            path: canon,
            dev,
            ino,
        })
    }

    /// Re-verifies that the pinned directory still exists at the exact same canonical,
    /// symlink-free path with the same on-disk identity (`dev`/`ino` on Unix).
    pub fn verify(&self) -> Option<PathBuf> {
        if !has_no_symlink_components(&self.path) {
            return None;
        }
        let meta = std::fs::symlink_metadata(&self.path).ok()?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return None;
        }
        let canon = tamma_core::paths::canonicalize(&self.path).ok()?;
        if canon != self.path {
            return None;
        }
        #[cfg(unix)]
        {
            let (dev, ino) = dir_dev_ino(&meta);
            if let (Some(want_dev), Some(want_ino)) = (self.dev, self.ino) {
                if dev != Some(want_dev) || ino != Some(want_ino) {
                    return None;
                }
            } else {
                return None;
            }
        }
        Some(self.path.clone())
    }
}

#[cfg(unix)]
fn dir_dev_ino(meta: &std::fs::Metadata) -> (Option<u64>, Option<u64>) {
    use std::os::unix::fs::MetadataExt;
    (Some(meta.dev()), Some(meta.ino()))
}

#[cfg(not(unix))]
fn dir_dev_ino(_meta: &std::fs::Metadata) -> (Option<u64>, Option<u64>) {
    (None, None)
}

/// True when `path` is absolute, normalized (no `.` or `..`), and every prefix exists without
/// traversing any symlink.
pub(crate) fn has_no_symlink_components(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(p) => cur.push(p.as_os_str()),
            std::path::Component::RootDir => cur.push(comp.as_os_str()),
            std::path::Component::Normal(seg) => {
                cur.push(seg);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) if !meta.file_type().is_symlink() => {}
                    _ => return false,
                }
            }
            std::path::Component::CurDir | std::path::Component::ParentDir => return false,
        }
    }
    true
}

/// One managed worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    pub worktree_id: String,
    pub repo_id: String,
    pub repo_common_dir: PathBuf,
    /// Pinned on-disk identity of `repo_common_dir` captured at registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_dir_pin: Option<DirPin>,
    /// Pinned on-disk identity of the original (main) checkout captured at registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_checkout_pin: Option<DirPin>,
    pub workflow_id: String,
    pub worktree_path: PathBuf,
    pub mode: CheckoutMode,
    /// Full managed branch ref (`refs/heads/tamma/<id>`) in branch mode.
    pub branch: Option<String>,
    pub requested_base_ref: String,
    pub resolved_base_ref: Option<String>,
    pub resolved_base_oid: String,
    /// The base-branch commits [`Workspace::sync_branch`](crate::Workspace::sync_branch) set out
    /// to merge into this worktree, or found there, oldest first, each recorded before its
    /// merge. For a run that lands on the remote, only
    /// commits just fetched from it ([`LandsOn`](crate::LandsOn)). Never a commit of the run: see [`Workspace::effective_base`](crate::Workspace::effective_base).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub synced_base_oids: Vec<String>,
    /// The checkout started from the freshly fetched remote default branch.
    #[serde(default)]
    pub started_from_origin: bool,
    pub head: Option<String>,
    pub ownership_state: Ownership,
    /// Crash-cleanup handle recorded with the intent and as the Git worktree lock reason.
    pub operation_id: String,
    /// Monotonic fence bumped on every daemon-initiated content mutation.
    pub generation: u64,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Result of the project setup command (absent when no setup hook is installed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<crate::setup::SetupStatus>,
    /// Result of worktree dependency provisioning (cloned, linked, installed, pending, or none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<crate::deps::DepsRecord>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub version: u32,
    pub worktrees: Vec<WorktreeRecord>,
    pub checkpoints: Vec<TurnCheckpoint>,
    /// Object databases that still own sealed checkpoints after a merged checkout is removed.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub archived_repos: std::collections::BTreeMap<String, PathBuf>,
    /// Each managed worktree's git folders and own guarded settings when it was made
    /// ([`crate::repo_guard`]), by worktree id. Local only: kept out of [`WorktreeRecord`],
    /// which clients see.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub repo_states: std::collections::BTreeMap<String, crate::repo_guard::RepoState>,
}

impl Manifest {
    pub fn load(path: &Path) -> Result<Manifest> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let mut manifest: Manifest = serde_json::from_slice(&bytes)?;
                if manifest.version != MANIFEST_VERSION {
                    return Err(GitError::Registry(format!(
                        "unsupported registry version {}",
                        manifest.version
                    )));
                }
                // Imported manifests may predate process-compatible worktree paths.
                for worktree in &mut manifest.worktrees {
                    worktree.worktree_path =
                        tamma_core::paths::simplified(&worktree.worktree_path).to_owned();
                }
                Ok(manifest)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Manifest {
                version: MANIFEST_VERSION,
                ..Manifest::default()
            }),
            Err(e) => Err(e.into()),
        }
    }

    /// Atomically replaces the manifest on disk.
    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| GitError::Registry("registry path has no parent".into()))?;
        let tmp = dir.join(format!(".registry-{}.tmp", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec_pretty(self)?;
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        sync_dir(dir);
        Ok(())
    }

    pub fn worktree(&self, id: &str) -> Option<&WorktreeRecord> {
        self.worktrees.iter().find(|w| w.worktree_id == id)
    }

    pub fn worktree_mut(&mut self, id: &str) -> Option<&mut WorktreeRecord> {
        self.worktrees.iter_mut().find(|w| w.worktree_id == id)
    }

    pub fn checkpoint(&self, id: &str) -> Option<&TurnCheckpoint> {
        self.checkpoints.iter().find(|c| c.checkpoint_id == id)
    }

    pub fn checkpoint_mut(&mut self, id: &str) -> Option<&mut TurnCheckpoint> {
        self.checkpoints.iter_mut().find(|c| c.checkpoint_id == id)
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(f) = std::fs::File::open(dir) {
        let _ = f.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

/// Validates a workflow id used as a path component and branch suffix.
pub fn validate_workflow_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !id.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(GitError::InvalidWorkflowId(id.chars().take(80).collect()))
    }
}

/// Validates a caller-supplied opaque id (run, turn) stored in the registry.
pub fn validate_opaque_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'));
    if ok {
        Ok(())
    } else {
        Err(GitError::InvalidId(id.chars().take(80).collect()))
    }
}

/// `TAMMA_HOME/worktrees` layout helpers.
#[derive(Debug, Clone)]
pub struct Layout {
    pub root: PathBuf,
}

impl Layout {
    pub fn manifest(&self) -> PathBuf {
        self.root.join("registry.json")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join(".tmp")
    }

    pub fn repo_dir(&self, repo_id: &str) -> PathBuf {
        self.root.join(repo_id)
    }

    pub fn worktree_path(&self, repo_id: &str, workflow_id: &str) -> PathBuf {
        self.repo_dir(repo_id).join(workflow_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_ids() {
        assert!(validate_workflow_id("wf-1_A").is_ok());
        for bad in ["", "-x", "a/b", "..", "a b", &"x".repeat(65)] {
            assert!(validate_workflow_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn manifest_round_trip_is_atomic() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("registry.json");
        let m = Manifest::load(&path).unwrap();
        assert_eq!(m.version, MANIFEST_VERSION);
        m.save(&path).unwrap();
        let again = Manifest::load(&path).unwrap();
        assert!(again.worktrees.is_empty());
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }
}
