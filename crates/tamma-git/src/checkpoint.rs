//! Turn checkpoints.
//!
//! A snapshot records the full worktree content — tracked files (staged or not, including
//! deletions, renames, symlinks and binaries) plus eligible non-ignored untracked files — as a
//! Git tree built in a **private index**:
//!
//! 1. copy the real index to a daemon temp file (or start empty / from `HEAD`);
//! 2. record the user's staged tree from that copy (`write-tree`);
//! 3. `git add -u` and `git add <eligible untracked>` against the copy;
//! 4. `write-tree`, then `commit-tree` with a fixed identity, and pin the commit under
//!    `refs/tamma/cp/<checkpoint>/<label>` so GC keeps it.
//!
//! The user's index file is never opened for writing (and `GIT_OPTIONAL_LOCKS=0` keeps even
//! read commands from refreshing it). HEAD is read before and after; if it moves the capture is
//! retried and finally refused as unstable.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::attribution::{self, Attribution};
use crate::error::{GitError, Result};
use crate::nested;
use crate::registry::{validate_opaque_id, Ownership, WorktreeRecord};
use crate::runner::{split_nul, Git};
use crate::worktrees::{nul_list, nul_paths};
use crate::Workspace;

const CAPTURE_ATTEMPTS: usize = 3;

/// Why a file was left out of a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    TooLarge,
    TooMany,
    NestedRepository,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub size: Option<u64>,
    pub reason: SkipReason,
}

/// One captured worktree state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// `HEAD` at capture time (`None` on an unborn branch).
    pub head: Option<String>,
    /// Tree of the full worktree content.
    pub tree: String,
    /// Pinned snapshot commit (`tree` with parent `head`).
    pub commit: String,
    /// Tree of the user's staged index, when it has no unresolved conflicts.
    pub index_tree: Option<String>,
    /// Unresolved merge conflicts were present.
    pub conflicted: bool,
    pub untracked_files: usize,
    pub skipped: Vec<SkippedFile>,
    pub captured_at: String,
}

/// Kind of a managed incoming integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationMode {
    /// Fast-forward only.
    FastForward,
    /// Merge (fast-forward when possible).
    #[default]
    Merge,
}

/// Pre/post snapshots around one controlled fetch-and-integrate or merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingBoundary {
    pub target_ref: String,
    pub target_oid: String,
    pub mode: IntegrationMode,
    pub pre: Snapshot,
    pub post: Snapshot,
    /// The integration stopped with unresolved conflicts.
    pub conflicted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointState {
    Open,
    Sealed,
    Restored,
}

/// The checkpoint of one canonical app turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpoint {
    pub checkpoint_id: String,
    pub worktree_id: String,
    pub run_id: String,
    pub turn_id: String,
    pub state: CheckpointState,
    pub before: Snapshot,
    pub after: Option<Snapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_commit: Option<String>,
    pub boundaries: Vec<IncomingBoundary>,
    pub attribution: Attribution,
    /// Registry generation when the turn began.
    pub generation: u64,
    pub created_at: String,
}

impl TurnCheckpoint {
    /// Compact capture metadata shared by checkpoint event producers.
    pub fn event_payload(&self) -> serde_json::Value {
        serde_json::json!({
            "checkpoint_id": self.checkpoint_id,
            "worktree_id": self.worktree_id,
            "run_id": self.run_id,
            "turn_id": self.turn_id,
            "state": self.state,
            "before": {"head": self.before.head, "tree": self.before.tree, "commit": self.before.commit},
            "after": self.after.as_ref().map(|a| serde_json::json!({"head": a.head, "tree": a.tree, "commit": a.commit})),
            "incoming_boundaries": self.boundaries.iter().map(|b| serde_json::json!({
                "target_ref": b.target_ref, "target_oid": b.target_oid, "conflicted": b.conflicted,
                "pre": b.pre.commit, "post": b.post.commit,
            })).collect::<Vec<_>>(),
            "attribution": self.attribution,
            "skipped_files": self.after.as_ref().unwrap_or(&self.before).skipped.len(),
        })
    }

    /// Daemon-owned refs pinning this checkpoint's snapshot commits.
    pub fn pin_refs(&self) -> Vec<String> {
        let mut refs = vec![pin_ref(&self.checkpoint_id, "before")];
        for i in 0..self.boundaries.len() {
            refs.push(pin_ref(&self.checkpoint_id, &format!("pre-{i}")));
            refs.push(pin_ref(&self.checkpoint_id, &format!("post-{i}")));
        }
        if self.after.is_some() {
            refs.push(pin_ref(&self.checkpoint_id, "after"));
            refs.push(pin_ref(&self.checkpoint_id, "reviewed"));
            refs.push(pin_ref(&self.checkpoint_id, "index"));
        }
        refs
    }

    /// HEAD the worktree is expected to be on now (after the last observed transition).
    pub fn expected_head(&self) -> Option<&str> {
        self.boundaries
            .last()
            .map(|b| &b.post)
            .unwrap_or(&self.before)
            .head
            .as_deref()
    }
}

/// Writes the private index copy **with the real index's mtime**. Git's racy-clean detection
/// compares entry mtimes against the index file's own mtime; a copy stamped "now" would make a
/// same-size file edited in the same timestamp tick as the last index write look unchanged.
fn copy_index(real: &Path, tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let modified = std::fs::metadata(real)?.modified()?;
    std::fs::write(tmp, bytes)?;
    let f = std::fs::OpenOptions::new().write(true).open(tmp)?;
    f.set_times(
        std::fs::FileTimes::new()
            .set_modified(modified)
            .set_accessed(modified),
    )
}

pub(crate) fn pin_ref(checkpoint_id: &str, label: &str) -> String {
    format!("refs/tamma/cp/{checkpoint_id}/{label}")
}

impl Workspace {
    /// Begins a turn: captures and pins the `before` snapshot and persists the checkpoint before
    /// returning (i.e. before any provider handoff).
    pub fn checkpoint_begin(
        &self,
        worktree_id: &str,
        run_id: &str,
        turn_id: &str,
    ) -> Result<TurnCheckpoint> {
        self.begin_revision(worktree_id, run_id, turn_id, None)
    }

    /// Open a revised turn against the same baseline so its diff includes all revisions.
    pub fn begin_revision(
        &self,
        worktree_id: &str,
        run_id: &str,
        turn_id: &str,
        previous: Option<&str>,
    ) -> Result<TurnCheckpoint> {
        validate_opaque_id(run_id)?;
        validate_opaque_id(turn_id)?;
        let rec = self.active(worktree_id)?;
        let _guard = self.lock_record(&rec);
        if let Some(open) = self.read(|m| {
            m.checkpoints
                .iter()
                .find(|c| c.worktree_id == worktree_id && c.state == CheckpointState::Open)
                .map(|c| c.checkpoint_id.clone())
        }) {
            return Err(GitError::Conflict(format!(
                "worktree {worktree_id} already has open checkpoint {open}"
            )));
        }
        let git = self.guarded_git(&rec)?;
        let checkpoint_id = uuid::Uuid::now_v7().to_string();
        let before = if let Some(previous) = previous {
            let cp = self.checkpoint(previous)?;
            if cp.worktree_id != worktree_id || cp.run_id != run_id || cp.after.is_none() {
                return Err(GitError::Conflict("invalid revision baseline".into()));
            }
            cp.before
        } else {
            self.snapshot_with_git(&git, &rec.worktree_path)?
        };
        Self::pin(
            &git,
            &rec.worktree_path,
            &checkpoint_id,
            "before",
            &before.commit,
        )?;
        let mut attribution = Attribution::clean();
        if before.conflicted {
            attribution.add_reason("turn started with unresolved merge conflicts");
        }
        let cp = TurnCheckpoint {
            checkpoint_id: checkpoint_id.clone(),
            worktree_id: worktree_id.to_owned(),
            run_id: run_id.to_owned(),
            turn_id: turn_id.to_owned(),
            state: CheckpointState::Open,
            before,
            after: None,
            reviewed_commit: None,
            boundaries: Vec::new(),
            attribution,
            generation: rec.generation,
            created_at: tamma_core::now_rfc3339(),
        };
        self.mutate(|m| {
            m.checkpoints.push(cp.clone());
            Ok(())
        })?;
        Ok(cp)
    }

    /// Ends a turn: captures the `after` snapshot, checks for unobserved base transitions and
    /// seals the checkpoint.
    pub fn checkpoint_end(&self, checkpoint_id: &str) -> Result<TurnCheckpoint> {
        self.checkpoint_end_with_after(checkpoint_id)
            .map(|(cp, _)| cp)
    }

    /// [`Self::checkpoint_end`], also returning the `after` snapshot it captured and stored.
    pub fn checkpoint_end_with_after(
        &self,
        checkpoint_id: &str,
    ) -> Result<(TurnCheckpoint, Snapshot)> {
        let cp = self.checkpoint(checkpoint_id)?;
        let rec = self.active(&cp.worktree_id)?;
        let _guard = self.lock_record(&rec);
        let cp = self.checkpoint(checkpoint_id)?;
        if cp.state != CheckpointState::Open {
            return Err(GitError::Conflict(format!(
                "checkpoint {checkpoint_id} is already sealed"
            )));
        }
        let git = self.guarded_git(&rec)?;
        let after = self.snapshot_with_git(&git, &rec.worktree_path)?;
        Self::pin(
            &git,
            &rec.worktree_path,
            checkpoint_id,
            "after",
            &after.commit,
        )?;
        let mut attribution = cp.attribution.clone();
        attribution::check_transition(
            self,
            &rec,
            cp.expected_head(),
            after.head.as_deref(),
            "turn end",
            &mut attribution,
        )?;
        if after.conflicted {
            attribution.add_reason("unresolved merge conflicts at turn end");
        }
        self.mutate(|m| {
            let c = m
                .checkpoint_mut(checkpoint_id)
                .ok_or_else(|| GitError::NotFound(format!("checkpoint {checkpoint_id}")))?;
            c.after = Some(after.clone());
            c.attribution = attribution.clone();
            c.state = CheckpointState::Sealed;
            if let Some(r) = m.worktree_mut(&rec.worktree_id) {
                r.head = after.head.clone();
                r.updated_at = tamma_core::now_rfc3339();
            }
            Ok(())
        })?;
        Ok((self.checkpoint(checkpoint_id)?, after))
    }

    /// Runs a managed incoming integration (merge or fast-forward of `target_ref`) inside an
    /// open turn, sealing the authored delta on each side with pre/post snapshots. A secret
    /// file it would bring in stops it before it starts ([`GitError::SecretBlocked`]).
    pub fn integrate(
        &self,
        checkpoint_id: &str,
        target_ref: &str,
        mode: IntegrationMode,
    ) -> Result<TurnCheckpoint> {
        let cp = self.checkpoint(checkpoint_id)?;
        let rec = self.active(&cp.worktree_id)?;
        let _guard = self.lock_record(&rec);
        let cp = self.checkpoint(checkpoint_id)?;
        if cp.state != CheckpointState::Open {
            return Err(GitError::Conflict(format!(
                "checkpoint {checkpoint_id} is not open"
            )));
        }
        let wt = &rec.worktree_path;
        let git = self.guarded_git(&rec)?;
        let target = git.resolve_commit(wt, target_ref)?;
        let head = git.head(wt)?;
        // Check incoming history before taking a snapshot or creating a boundary ref.
        crate::hygiene::guard(
            &crate::hygiene::range_changes(&git, wt, head.as_deref(), &target.oid)?,
            crate::hygiene::Guarded::Commit,
        )?;
        if let (IntegrationMode::Merge, Some(head)) = (mode, &head) {
            nested::check_merge(&git, wt, head, &target.oid)?;
        }
        let pre = self.snapshot_with_git(&git, wt)?;
        if pre.head != head {
            return Err(GitError::Unstable);
        }
        let index = cp.boundaries.len();
        let mut attribution = cp.attribution.clone();
        attribution::check_transition(
            self,
            &rec,
            cp.expected_head(),
            pre.head.as_deref(),
            "integration start",
            &mut attribution,
        )?;

        Self::pin(
            &git,
            wt,
            checkpoint_id,
            &format!("pre-{index}"),
            &pre.commit,
        )?;
        // The repository's own `merge.autostash` must not stash: that runs the filters of
        // repositories nested in the checkout (see `nested::check_merge` for git's own stash).
        let mut cmd = git
            .cmd(wt)
            .args(["merge", "--no-edit", "--no-autostash", "--no-verify"]);
        if !git.has_identity(wt)? {
            cmd = cmd.checkpoint_identity();
        }
        cmd = match mode {
            IntegrationMode::FastForward => cmd.arg("--ff-only"),
            IntegrationMode::Merge => cmd.arg("--ff"),
        };
        let merged = cmd
            .arg("-m")
            .arg(format!("Merge {target_ref} (tamma managed integration)"))
            .arg("--end-of-options")
            .arg(&target.oid)
            .run_allow_fail()?;
        let post = self.snapshot_with_git(&git, wt)?;
        if !merged.success() && !post.conflicted {
            // Git refused before changing anything (e.g. non-fast-forward, local changes).
            return Err(crate::runner::command_error(&["merge"], &merged));
        }
        Self::pin(
            &git,
            wt,
            checkpoint_id,
            &format!("post-{index}"),
            &post.commit,
        )?;
        let conflicted = post.conflicted;
        if conflicted {
            attribution.add_reason(format!(
                "integration of {target_ref} stopped with unresolved conflicts"
            ));
        }
        let boundary = IncomingBoundary {
            target_ref: target_ref.to_owned(),
            target_oid: target.oid,
            mode,
            pre,
            post: post.clone(),
            conflicted,
        };
        self.mutate(|m| {
            let c = m
                .checkpoint_mut(checkpoint_id)
                .ok_or_else(|| GitError::NotFound(format!("checkpoint {checkpoint_id}")))?;
            c.boundaries.push(boundary.clone());
            c.attribution = attribution.clone();
            if let Some(r) = m.worktree_mut(&rec.worktree_id) {
                r.head = post.head.clone();
                r.generation += 1;
                r.updated_at = tamma_core::now_rfc3339();
            }
            Ok(())
        })?;
        self.checkpoint(checkpoint_id)
    }

    pub fn checkpoint(&self, checkpoint_id: &str) -> Result<TurnCheckpoint> {
        self.read(|m| m.checkpoint(checkpoint_id).cloned())
            .ok_or_else(|| GitError::NotFound(format!("checkpoint {checkpoint_id}")))
    }

    /// The checkpoint for a turn of a worktree.
    pub fn checkpoint_for_turn(&self, worktree_id: &str, turn_id: &str) -> Result<TurnCheckpoint> {
        self.read(|m| {
            m.checkpoints
                .iter()
                .rev()
                .find(|c| c.worktree_id == worktree_id && c.turn_id == turn_id)
                .cloned()
        })
        .ok_or_else(|| GitError::NotFound(format!("checkpoint for turn {turn_id}")))
    }

    /// How many checkpoints each repository holds (by its Git common dir), including those of
    /// worktrees whose checkout was removed but whose checkpoints were kept.
    pub fn checkpoint_counts(&self) -> std::collections::BTreeMap<std::path::PathBuf, u64> {
        self.read(|m| {
            let mut out = std::collections::BTreeMap::new();
            for cp in &m.checkpoints {
                let repo = m
                    .worktrees
                    .iter()
                    .find(|w| w.worktree_id == cp.worktree_id)
                    .map(|w| &w.repo_common_dir)
                    .or_else(|| m.archived_repos.get(&cp.worktree_id));
                if let Some(repo) = repo {
                    *out.entry(repo.clone()).or_insert(0) += 1;
                }
            }
            out
        })
    }

    pub fn checkpoints(&self, worktree_id: &str) -> Vec<TurnCheckpoint> {
        self.read(|m| {
            m.checkpoints
                .iter()
                .filter(|c| c.worktree_id == worktree_id)
                .cloned()
                .collect()
        })
    }

    pub(crate) fn active(&self, worktree_id: &str) -> Result<WorktreeRecord> {
        let rec = self.get(worktree_id)?;
        if rec.ownership_state != Ownership::Active {
            return Err(GitError::Conflict(format!(
                "worktree {worktree_id} is {}",
                rec.ownership_state.as_str()
            )));
        }
        Ok(rec)
    }

    fn pin(git: &Git, worktree: &Path, checkpoint_id: &str, label: &str, oid: &str) -> Result<()> {
        git.cmd(worktree)
            .args(["update-ref", "--end-of-options"])
            .arg(pin_ref(checkpoint_id, label))
            .arg(oid)
            .run()?;
        Ok(())
    }

    pub fn pin_reviewed(&self, cp: &TurnCheckpoint, head: &str) -> Result<()> {
        let rec = self.active(&cp.worktree_id)?;
        let _guard = self.lock_record(&rec);
        let rec = self.active(&cp.worktree_id)?;
        let git = self.guarded_git(&rec)?;
        Self::pin(
            &git,
            &rec.worktree_path,
            &cp.checkpoint_id,
            "reviewed",
            head,
        )?;
        self.mutate(|m| {
            let stored = m
                .checkpoint_mut(&cp.checkpoint_id)
                .ok_or_else(|| GitError::NotFound(cp.checkpoint_id.clone()))?;
            stored.reviewed_commit = Some(head.to_owned());
            Ok(())
        })
    }

    /// Captures the worktree content without touching the user's index.
    pub fn snapshot(&self, worktree: &Path) -> Result<Snapshot> {
        let path = tamma_core::paths::canonicalize(worktree)?;
        let rec = self.read(|m| {
            m.worktrees
                .iter()
                .find(|r| r.worktree_path == path)
                .cloned()
        });
        match rec {
            Some(rec) => self.snapshot_with_git(&self.guarded_git(&rec)?, &path),
            None => self.snapshot_with_git(&self.git, &path),
        }
    }

    /// Captures the worktree using the caller's guarded runner.
    pub fn snapshot_with_git(&self, git: &Git, worktree: &Path) -> Result<Snapshot> {
        for _ in 0..CAPTURE_ATTEMPTS {
            let head_before = git.head(worktree)?;
            let tmp_index = self.temp_path("idx");
            let snap = self.capture_with_index(git, worktree, head_before.as_deref(), &tmp_index);
            let _ = std::fs::remove_file(&tmp_index);
            let _ = std::fs::remove_file(tmp_index.with_extension("lock"));
            let snap = snap?;
            let head_after = git.head(worktree)?;
            if head_after == head_before {
                return Ok(snap);
            }
        }
        Err(GitError::Unstable)
    }

    fn capture_with_index(
        &self,
        git: &Git,
        wt: &Path,
        head: Option<&str>,
        tmp: &Path,
    ) -> Result<Snapshot> {
        let real_index = git
            .cmd(wt)
            .args(["rev-parse", "--path-format=absolute", "--git-path", "index"])
            .run()?
            .text();
        let conflicted = !git
            .cmd(wt)
            .args(["ls-files", "--unmerged", "-z"])
            .run()?
            .stdout
            .is_empty();
        match std::fs::read(&real_index) {
            Ok(bytes) => copy_index(Path::new(&real_index), tmp, &bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut cmd = git.cmd(wt).index_file(tmp).arg("read-tree");
                cmd = match head {
                    Some(h) => cmd.arg("--end-of-options").arg(h),
                    None => cmd.arg("--empty"),
                };
                cmd.run()?;
            }
            Err(e) => return Err(e.into()),
        }
        let index_tree = if conflicted {
            None
        } else {
            let out = git
                .cmd(wt)
                .index_file(tmp)
                .arg("write-tree")
                .run_allow_fail()?;
            out.success().then(|| out.text())
        };

        // Tracked content (modifications, deletions, conflict resolution by worktree content).
        nested::stage(git, wt, Some(tmp), nested::Stage::Tracked)?;

        // Eligible non-ignored untracked files.
        let untracked = nul_paths(
            &git.cmd(wt)
                .index_file(tmp)
                .args(["ls-files", "-z", "--others", "--exclude-standard"])
                .run()?
                .stdout,
        );
        let linked_deps = self.linked_dep_entries_for(wt);
        let mut eligible = Vec::new();
        let mut skipped = Vec::new();
        for path in untracked {
            if path.ends_with('/') {
                skipped.push(SkippedFile {
                    path,
                    size: None,
                    reason: SkipReason::NestedRepository,
                });
                continue;
            }
            if linked_deps.iter().any(|e| e == &path)
                && std::fs::symlink_metadata(wt.join(&path))
                    .is_ok_and(|m| m.file_type().is_symlink())
            {
                continue;
            }
            match std::fs::symlink_metadata(wt.join(&path)) {
                Ok(meta) if meta.file_type().is_symlink() => eligible.push(path),
                Ok(meta) if meta.len() > self.config.max_snapshot_file_bytes => {
                    skipped.push(SkippedFile {
                        path,
                        size: Some(meta.len()),
                        reason: SkipReason::TooLarge,
                    })
                }
                Ok(meta) if eligible.len() >= self.config.max_untracked_files => {
                    skipped.push(SkippedFile {
                        path,
                        size: Some(meta.len()),
                        reason: SkipReason::TooMany,
                    })
                }
                Ok(_) => eligible.push(path),
                Err(_) => skipped.push(SkippedFile {
                    path,
                    size: None,
                    reason: SkipReason::Unreadable,
                }),
            }
        }
        if !eligible.is_empty() {
            git.cmd(wt)
                .index_file(tmp)
                .args(["add", "--pathspec-from-file=-", "--pathspec-file-nul"])
                .stdin(nul_list(eligible.iter().map(String::as_str)))
                .run()?;
        }
        let tree = git.cmd(wt).index_file(tmp).arg("write-tree").run()?.text();
        let mut commit = git
            .cmd(wt)
            .checkpoint_identity()
            .env("GIT_AUTHOR_DATE", "@0 +0000")
            .env("GIT_COMMITTER_DATE", "@0 +0000")
            .args(["commit-tree", "-m", "tamma turn snapshot"]);
        if let Some(h) = head {
            commit = commit.args(["-p", h]);
        }
        let commit = commit.arg("--end-of-options").arg(&tree).run()?.text();
        Ok(Snapshot {
            head: head.map(str::to_owned),
            tree,
            commit,
            index_tree,
            conflicted,
            untracked_files: eligible.len(),
            skipped,
            captured_at: tamma_core::now_rfc3339(),
        })
    }

    /// Paths that differ between two snapshot commits (no rename detection).
    pub(crate) fn changed_paths(&self, wt: &Path, from: &str, to: &str) -> Result<Vec<String>> {
        let out = self
            .git
            .cmd(wt)
            .args([
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-only",
                "--no-commit-id",
            ])
            .arg("--end-of-options")
            .args([from, to])
            .run()?;
        Ok(split_nul(&out.stdout)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect())
    }
}
