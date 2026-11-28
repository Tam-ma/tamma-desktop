//! Guarded rollback of a sealed turn.
//!
//! Every precondition is verified under the repository lock **before** the first write:
//! generation fence, sealed checkpoint, provider rollback capability, compatible turn (no
//! managed integration, clean attribution), unchanged HEAD, no conflicts, and worktree content
//! identical to the `after` snapshot. Only then are the turn's paths put back to their `before`
//! content — through `checkout-index` from a private index (the user's index is untouched) and explicit
//! removal of files the turn created. The result is verified against the `before` tree.

use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::checkpoint::CheckpointState;
use crate::error::{GitError, RestoreRefusal, Result};
use crate::registry::Ownership;
use crate::worktrees::nul_list;
use crate::Workspace;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreRequest {
    /// Registry generation the caller observed; stale callers are refused.
    pub expected_generation: u64,
    /// The caller needs the provider to roll back its own conversation state as well.
    #[serde(default)]
    pub require_provider_rollback: bool,
    /// The provider can perform a native rollback.
    #[serde(default)]
    pub provider_rollback_supported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreOutcome {
    pub checkpoint_id: String,
    pub restored_paths: Vec<String>,
    pub removed_paths: Vec<String>,
    pub generation: u64,
}

impl Workspace {
    /// Verifies every restore precondition without writing. Returns the paths that would change.
    pub fn restore_preflight(
        &self,
        checkpoint_id: &str,
        req: &RestoreRequest,
    ) -> Result<Vec<String>> {
        let cp = self.checkpoint(checkpoint_id)?;
        let rec = self.get(&cp.worktree_id)?;
        let _guard = self.lock_record(&rec);
        self.preflight_locked(checkpoint_id, req)
    }

    fn preflight_locked(&self, checkpoint_id: &str, req: &RestoreRequest) -> Result<Vec<String>> {
        let refuse = |r| Err(GitError::RestoreRefused(r));
        let cp = self.checkpoint(checkpoint_id)?;
        let rec = self.get(&cp.worktree_id)?;
        if rec.ownership_state != Ownership::Active {
            return refuse(RestoreRefusal::NotActive {
                state: rec.ownership_state.as_str().into(),
            });
        }
        if rec.generation != req.expected_generation {
            return refuse(RestoreRefusal::GenerationMismatch {
                expected: req.expected_generation,
                actual: rec.generation,
            });
        }
        let Some(after) = cp
            .after
            .as_ref()
            .filter(|_| cp.state == CheckpointState::Sealed)
        else {
            return refuse(RestoreRefusal::CheckpointOpen);
        };
        if req.require_provider_rollback && !req.provider_rollback_supported {
            return refuse(RestoreRefusal::ProviderRollbackUnsupported);
        }
        if !cp.boundaries.is_empty() {
            return refuse(RestoreRefusal::IncompatibleTurn {
                detail: "the turn spans a managed integration".into(),
            });
        }
        if !cp.attribution.is_clean() {
            return refuse(RestoreRefusal::IncompatibleTurn {
                detail: cp.attribution.reasons.join("; "),
            });
        }
        let wt = &rec.worktree_path;
        let head = self.git.head(wt)?;
        if head != after.head {
            return refuse(RestoreRefusal::HeadMoved {
                expected: after.head.clone(),
                actual: head,
            });
        }
        let now = self.snapshot(wt)?;
        if now.conflicted {
            return refuse(RestoreRefusal::Conflicted);
        }
        if now.tree != after.tree {
            let paths = self.changed_paths(wt, &after.commit, &now.commit)?;
            return refuse(RestoreRefusal::WorktreeChanged { paths });
        }
        self.changed_paths(wt, &cp.before.commit, &after.commit)
    }

    /// Restores the turn's paths to their `before` content after a full preflight.
    pub fn restore(&self, checkpoint_id: &str, req: &RestoreRequest) -> Result<RestoreOutcome> {
        let cp = self.checkpoint(checkpoint_id)?;
        let rec = self.get(&cp.worktree_id)?;
        let _guard = self.lock_record(&rec);
        let paths = self.preflight_locked(checkpoint_id, req)?;
        let wt = rec.worktree_path.as_path();
        let before = &cp.before.commit;

        // Split into paths that exist in `before` (restore) and turn-created ones (remove).
        let mut restore = Vec::new();
        let mut remove = Vec::new();
        for p in &paths {
            check_relative(p)?;
            let exists = self
                .git
                .cmd(wt)
                .args(["cat-file", "-e", "--end-of-options"])
                .arg(format!("{before}:{p}"))
                .run_allow_fail()?
                .success();
            if exists {
                restore.push(p.clone());
            } else {
                remove.push(p.clone());
            }
        }
        for p in &remove {
            remove_inside(wt, p)?;
        }
        if !restore.is_empty() {
            // Check the `before` content out through a private index so the user's index is
            // never written (even `restore --worktree` may refresh stat data in it).
            let tmp = self.temp_path("restore-idx");
            let result = self
                .git
                .cmd(wt)
                .index_file(&tmp)
                .args(["read-tree", "--end-of-options", before.as_str()])
                .run()
                .and_then(|_| {
                    self.git
                        .cmd(wt)
                        .index_file(&tmp)
                        .args(["checkout-index", "--force", "-z", "--stdin"])
                        .stdin(nul_list(restore.iter().map(String::as_str)))
                        .run()
                });
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(tmp.with_extension("lock"));
            result?;
        }
        let check = self.snapshot(wt)?;
        if check.tree != cp.before.tree {
            let left = self.changed_paths(wt, &cp.before.commit, &check.commit)?;
            return Err(GitError::Conflict(format!(
                "restore finished but {} path(s) still differ from the checkpoint: {left:?}",
                left.len()
            )));
        }
        let generation = self.mutate(|m| {
            let mut generation = 0;
            if let Some(r) = m.worktree_mut(&rec.worktree_id) {
                r.generation += 1;
                r.updated_at = tamma_core::now_rfc3339();
                generation = r.generation;
            }
            if let Some(c) = m.checkpoint_mut(checkpoint_id) {
                c.state = CheckpointState::Restored;
            }
            Ok(generation)
        })?;
        Ok(RestoreOutcome {
            checkpoint_id: checkpoint_id.to_owned(),
            restored_paths: restore,
            removed_paths: remove,
            generation,
        })
    }
}

fn check_relative(p: &str) -> Result<()> {
    let path = Path::new(p);
    let ok = !p.is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)));
    if ok {
        Ok(())
    } else {
        Err(GitError::UnsafePath(p.to_owned()))
    }
}

/// Removes `rel` under `root`, refusing to follow a symlinked parent out of the worktree, and
/// prunes directories the removal left empty.
fn remove_inside(root: &Path, rel: &str) -> Result<()> {
    let target = root.join(rel);
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = Path::new(rel).components().collect();
    for c in &comps[..comps.len().saturating_sub(1)] {
        cur.push(c);
        let meta = std::fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(GitError::UnsafePath(rel.to_owned()));
        }
    }
    match std::fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_dir() => return Err(GitError::UnsafePath(rel.to_owned())),
        Ok(_) => std::fs::remove_file(&target)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut parent = target.parent().map(Path::to_path_buf);
    while let Some(dir) = parent {
        if dir == root || std::fs::remove_dir(&dir).is_err() {
            break;
        }
        parent = dir.parent().map(Path::to_path_buf);
    }
    Ok(())
}
