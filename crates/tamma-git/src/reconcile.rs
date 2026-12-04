//! Restart reconciliation.
//!
//! Git is authoritative for which checkouts exist. On daemon start every registry row is matched
//! against `git worktree list --porcelain -z` of its repository:
//!
//! * a `pending` intent whose checkout Git registered at the reserved path, on the reserved
//!   branch (or detached) at the recorded OID, was created before the crash and is **promoted**;
//! * a `pending` intent with something else at the path is marked `orphaned` and preserved;
//! * a `pending` intent with nothing on disk is dropped (Git never ran or rolled back);
//! * an `active` row Git no longer lists is marked `missing` (the path is never deleted).
//!
//! Directories under the repo's managed folder that no row claims are reported as foreign and
//! left untouched. Nothing here deletes a dirty or unknown path.

use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::registry::{CheckoutMode, Ownership, WorktreeRecord};
use crate::worktrees::{same_path, GitWorktreeEntry};
use crate::Workspace;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    /// Pending intents proven complete and promoted to active.
    pub promoted: Vec<String>,
    /// Rows whose reserved path holds content the daemon cannot prove it owns.
    pub orphaned: Vec<String>,
    /// Active rows Git no longer lists.
    pub missing: Vec<String>,
    /// Pending intents with no checkout, dropped.
    pub dropped: Vec<String>,
    /// Unclaimed directories under managed folders (preserved).
    pub foreign_paths: Vec<PathBuf>,
    /// Active rows Git marks prunable (checkout directory gone).
    pub prunable: Vec<String>,
}

impl Workspace {
    /// Reconciles every registry row with Git. Safe to call at any time.
    pub fn reconcile(&self) -> Result<ReconcileReport> {
        let mut report = ReconcileReport::default();
        let records: Vec<WorktreeRecord> = self.read(|m| m.worktrees.clone());
        let mut repos: Vec<(PathBuf, String)> = records
            .iter()
            .map(|r| (r.repo_common_dir.clone(), r.repo_id.clone()))
            .collect();
        repos.sort();
        repos.dedup();

        for (common_dir, repo_id) in repos {
            let sample = records
                .iter()
                .find(|r| r.repo_common_dir == common_dir)
                .cloned();
            let Some(sample) = sample else { continue };
            let _guard = self.lock_record(&sample);
            let entries = if common_dir.is_dir() {
                self.git_worktrees(&common_dir).ok()
            } else {
                None
            };
            let rows: Vec<WorktreeRecord> = self.read(|m| {
                m.worktrees
                    .iter()
                    .filter(|w| w.repo_common_dir == common_dir)
                    .cloned()
                    .collect()
            });
            for rec in rows {
                let decision = classify(&rec, entries.as_deref(), self);
                self.apply(&rec, decision, &mut report)?;
            }

            // Foreign directories under this repo's managed folder.
            let claimed: HashSet<PathBuf> = self.read(|m| {
                m.worktrees
                    .iter()
                    .filter(|w| w.repo_id == repo_id)
                    .map(|w| w.worktree_path.clone())
                    .collect()
            });
            if let Ok(dir) = std::fs::read_dir(self.layout.repo_dir(&repo_id)) {
                for entry in dir.flatten() {
                    let p = entry.path();
                    if !claimed.contains(&p) {
                        report.foreign_paths.push(p);
                    }
                }
            }
        }
        report.foreign_paths.sort();
        Ok(report)
    }

    fn apply(
        &self,
        rec: &WorktreeRecord,
        decision: Decision,
        report: &mut ReconcileReport,
    ) -> Result<()> {
        let id = rec.worktree_id.clone();
        match decision {
            Decision::Keep { head, prunable } => {
                if prunable {
                    report.prunable.push(id.clone());
                }
                if head != rec.head {
                    self.mutate(|m| {
                        if let Some(r) = m.worktree_mut(&id) {
                            r.head = head;
                            r.updated_at = tamma_core::now_rfc3339();
                        }
                        Ok(())
                    })?;
                }
            }
            Decision::Promote { head } => {
                self.mutate(|m| {
                    if let Some(r) = m.worktree_mut(&id) {
                        r.ownership_state = Ownership::Active;
                        r.head = head;
                        r.generation = r.generation.max(1);
                        r.note = Some("promoted by restart reconciliation".into());
                        r.updated_at = tamma_core::now_rfc3339();
                    }
                    Ok(())
                })?;
                report.promoted.push(id);
            }
            Decision::Mark { state, note } => {
                if rec.ownership_state != state {
                    self.mutate(|m| {
                        if let Some(r) = m.worktree_mut(&id) {
                            r.ownership_state = state;
                            r.note = Some(note);
                            r.updated_at = tamma_core::now_rfc3339();
                        }
                        Ok(())
                    })?;
                }
                match state {
                    Ownership::Orphaned => report.orphaned.push(id),
                    Ownership::Missing => report.missing.push(id),
                    _ => {}
                }
            }
            Decision::Drop => {
                self.mutate(|m| {
                    m.worktrees.retain(|w| w.worktree_id != id);
                    m.repo_states.remove(id.as_str());
                    Ok(())
                })?;
                report.dropped.push(id);
            }
        }
        Ok(())
    }
}

enum Decision {
    Keep {
        head: Option<String>,
        prunable: bool,
    },
    Promote {
        head: Option<String>,
    },
    Mark {
        state: Ownership,
        note: String,
    },
    Drop,
}

fn classify(
    rec: &WorktreeRecord,
    entries: Option<&[GitWorktreeEntry]>,
    ws: &Workspace,
) -> Decision {
    let on_disk = std::fs::symlink_metadata(&rec.worktree_path).is_ok();
    let Some(entries) = entries else {
        return Decision::Mark {
            state: Ownership::Missing,
            note: "source repository is unavailable".into(),
        };
    };
    let entry = entries
        .iter()
        .find(|e| same_path(&e.path, &rec.worktree_path));
    match (rec.ownership_state, entry) {
        (Ownership::Pending, Some(e)) => {
            let branch_ok = match rec.mode {
                CheckoutMode::Branch => e.branch.is_some() && e.branch == rec.branch,
                CheckoutMode::Detached => e.detached,
            };
            let ours = e
                .locked
                .as_deref()
                .is_some_and(|reason| reason.contains(&rec.operation_id));
            let head = ws.git.head(&rec.worktree_path).ok().flatten();
            if branch_ok && head.as_deref() == Some(rec.resolved_base_oid.as_str()) && ours {
                Decision::Promote { head }
            } else {
                Decision::Mark {
                    state: Ownership::Orphaned,
                    note: "checkout at the reserved path does not match the recorded intent".into(),
                }
            }
        }
        (Ownership::Pending, None) if on_disk => Decision::Mark {
            state: Ownership::Orphaned,
            note: "reserved path exists but Git does not list it".into(),
        },
        (Ownership::Pending, None) => Decision::Drop,
        (_, Some(e)) => {
            let prunable = e.prunable.is_some();
            let head = if prunable {
                rec.head.clone()
            } else {
                ws.git.head(&rec.worktree_path).ok().flatten()
            };
            if rec.ownership_state == Ownership::Active {
                Decision::Keep { head, prunable }
            } else {
                // Orphaned / missing rows stay as they are until an operator acts.
                Decision::Mark {
                    state: rec.ownership_state,
                    note: rec.note.clone().unwrap_or_default(),
                }
            }
        }
        (Ownership::Active, None) => Decision::Mark {
            state: Ownership::Missing,
            note: "Git no longer lists this worktree".into(),
        },
        (state, None) => Decision::Mark {
            state,
            note: rec.note.clone().unwrap_or_default(),
        },
    }
}
