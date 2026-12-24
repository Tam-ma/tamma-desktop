//! Managed worktree branch synchronization with its base branch.
//!
//! Fetches the base branch when a remote is configured and merges it into the worktree's
//! managed branch (never touching the user's root checkout). On any merge conflict, aborts the
//! merge so the worktree is left clean at its pre-sync `HEAD`.

use std::path::Path;

use crate::error::{GitError, Result};
use crate::registry::WorktreeRecord;
use crate::runner::{command_error, is_full_oid, Git};
use crate::Workspace;

/// Result of syncing a managed worktree's branch with its base branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchSyncOutcome {
    /// Fetch and merge succeeded cleanly. `changed` is `true` only when `HEAD` moved
    /// (`head_before != head_after`).
    Synced {
        changed: bool,
        head_before: String,
        head_after: String,
        base_oid: String,
        tree: String,
    },
    /// Merging the base branch hit a conflict; the merge was aborted and the worktree was left
    /// clean at `head`.
    Conflict { head: String },
}

/// What a sync merges, and what it may record as the run's base.
struct BaseTip {
    /// The commit to merge.
    target: String,
    /// The base-branch commit in `target` that did not come from this computer's own refs: the
    /// remote's tip as just fetched, or, in a repository with no remote for the branch,
    /// `target`. `None` when the fetch failed: a stale or local ref can be moved by an agent.
    record: Option<String>,
}

impl Workspace {
    /// Advances the worktree's managed branch ref to an already-sealed commit `head` whose tree
    /// matches the current checkout, aligning the index without modifying working files.
    pub fn materialize_commit(
        &self,
        worktree_id: &str,
        head: &str,
        expected_tree: &str,
    ) -> Result<()> {
        if !is_full_oid(head) || !is_full_oid(expected_tree) {
            return Err(GitError::Conflict("invalid commit or tree oid".into()));
        }
        let rec = self.active(worktree_id)?;
        let _guard = self.lock_record(&rec);
        let rec = self.active(worktree_id)?;
        let git = self.guarded_git(&rec)?;
        let branch = rec
            .branch
            .as_deref()
            .ok_or_else(|| GitError::Conflict("worktree has no managed branch".into()))?;
        let wt = &rec.worktree_path;
        Self::ensure_on_branch(&git, wt, branch)?;
        if git.head(wt)?.as_deref() == Some(head) {
            return Ok(());
        }
        let current = self.snapshot_with_git(&git, wt)?;
        if current.conflicted || !current.skipped.is_empty() || current.tree != expected_tree {
            return Err(GitError::Conflict(
                "worktree no longer matches the sealed commit".into(),
            ));
        }
        let parent = current
            .head
            .ok_or_else(|| GitError::Conflict("worktree has no HEAD".into()))?;
        git.cmd(wt)
            .args(["update-ref", "--end-of-options", branch, head, &parent])
            .run()?;
        git.cmd(wt)
            .args(["read-tree", "--end-of-options", head])
            .run()?;
        self.record_head(&rec.worktree_id, head)
    }

    /// Brings a managed worktree's branch up to date with its base branch by fetching the base
    /// (when a remote is configured) and merging it in.
    ///
    /// Runs strictly inside the managed worktree (never the user's root checkout). On a merge
    /// conflict, runs `git merge --abort` so the worktree is left clean and returns
    /// [`BranchSyncOutcome::Conflict`]. A secret file in any commit the merge would bring in stops
    /// it before it starts ([`GitError::SecretBlocked`]). Every command runs with
    /// [`Workspace::guarded_git`]: no hook, no filter, the worktree's settings as recorded.
    pub fn sync_branch(&self, worktree_id: &str) -> Result<BranchSyncOutcome> {
        let rec = self.active(worktree_id)?;
        let _guard = self.lock_record(&rec);
        let rec = self.active(worktree_id)?;
        let git = self.guarded_git(&rec)?;
        let branch = rec
            .branch
            .as_deref()
            .ok_or_else(|| GitError::Conflict("worktree has no managed branch".into()))?;
        let wt = &rec.worktree_path;
        Self::ensure_on_branch(&git, wt, branch)?;

        let head_before = git
            .head(wt)?
            .ok_or_else(|| GitError::Conflict("worktree has no HEAD".into()))?;

        let base_ref = rec
            .resolved_base_ref
            .as_deref()
            .unwrap_or(&rec.requested_base_ref);
        let BaseTip {
            target: target_oid,
            record,
        } = self.fetch_and_resolve_base(&git, wt, base_ref)?;

        if self.git.is_ancestor(wt, &target_oid, &head_before)? {
            // `HEAD` got it another way: the agent merged it, or an older version of Tamma,
            // which recorded no base, synced it.
            self.record_synced_base(&git, &rec, record.as_deref())?;
            let tree = self.resolve_tree(wt, &head_before)?;
            return Ok(BranchSyncOutcome::Synced {
                changed: false,
                head_before: head_before.clone(),
                head_after: head_before,
                base_oid: target_oid,
                tree,
            });
        }

        // Every commit the merge brings in goes through the staged-secret guard first, commit
        // by commit (a secret committed and deleted again too).
        crate::hygiene::guard(
            &crate::hygiene::range_changes(&git, wt, Some(&head_before), &target_oid)?,
            crate::hygiene::Guarded::Commit,
        )?;
        crate::nested::check_merge(&git, wt, &head_before, &target_oid)?;
        // Before the merge: a stop between the two leaves a commit `HEAD` does not hold, which
        // `effective_base` skips, never a merged base nobody recorded.
        self.record_synced_base(&git, &rec, record.as_deref())?;
        let mut cmd = git.cmd(wt);
        if git.configured_identity(wt)?.is_some() {
            cmd = cmd.repository_identity()?;
        } else if !git.has_identity(wt)? {
            cmd = cmd.checkpoint_identity();
        }
        let merged = cmd
            .args([
                "merge",
                "--no-edit",
                // As for `integrate`.
                "--no-autostash",
                "--no-verify",
                "--ff",
                "--end-of-options",
                &target_oid,
            ])
            .run_allow_fail()?;

        if merged.success() {
            let head_after = self
                .git
                .head(wt)?
                .ok_or_else(|| GitError::Conflict("worktree lost HEAD after merge".into()))?;
            let tree = self.resolve_tree(wt, &head_after)?;
            let changed = head_before != head_after;
            if changed {
                self.record_head(&rec.worktree_id, &head_after)?;
            }
            return Ok(BranchSyncOutcome::Synced {
                changed,
                head_before,
                head_after,
                base_oid: target_oid,
                tree,
            });
        }

        let has_unmerged = !git
            .cmd(wt)
            .args(["ls-files", "--unmerged", "-z"])
            .run()?
            .stdout
            .is_empty();
        let has_merge_head = git
            .cmd(wt)
            .args(["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])
            .run_allow_fail()?
            .success();

        if has_merge_head || has_unmerged {
            git.cmd(wt).args(["merge", "--abort"]).run()?;
            return Ok(BranchSyncOutcome::Conflict { head: head_before });
        }

        Err(command_error(&["merge"], &merged))
    }

    /// The commit a managed worktree's own changes are measured against: the newest base-branch
    /// commit a sync brought in, else the commit the worktree was made from. Only what Tamma
    /// recorded counts, never `HEAD`, which an agent moves with a commit, an amend, a reset or
    /// another branch. A synced commit `HEAD` no longer holds (the merge failed, or the branch
    /// was reset before it) does not count. Read with [`Self::comparison_git`], so a changed git
    /// setting does not hide it.
    pub fn effective_base(&self, rec: &WorktreeRecord) -> Result<String> {
        let (git, _) = self.comparison_git(rec)?;
        let wt = &rec.worktree_path;
        if let Some(head) = git.head(wt)? {
            for synced in rec.synced_base_oids.iter().rev() {
                match git.is_ancestor(wt, synced, &head) {
                    Ok(true) => return Ok(synced.clone()),
                    Ok(false) => {}
                    // Pruned since (its merge failed, or the branch was reset): `HEAD` cannot
                    // hold a commit that is gone.
                    Err(_) if !Self::commit_exists(&git, wt, synced)? => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(rec.resolved_base_oid.clone())
    }

    /// The newest commits of the worktree's base branch that `HEAD` holds, however it got them:
    /// where `HEAD` meets the local base branch and its remote-tracking branch. An agent can
    /// move those refs, so this never says what the base is; it only says what a put-back must
    /// not undo. `git` is the worktree's ([`Self::comparison_git`]).
    pub fn held_base_commits(&self, git: &Git, rec: &WorktreeRecord) -> Result<Vec<String>> {
        let wt = &rec.worktree_path;
        let base_ref = rec
            .resolved_base_ref
            .as_deref()
            .unwrap_or(&rec.requested_base_ref);
        let mut refs = vec![base_ref.to_owned()];
        if let Some(branch) = base_ref.strip_prefix("refs/heads/") {
            if let Some((remote, remote_branch)) = self.remote_for_branch(wt, branch)? {
                refs.push(format!("refs/remotes/{remote}/{remote_branch}"));
            }
        } else if let Some((_, branch)) = base_ref
            .strip_prefix("refs/remotes/")
            .and_then(|rest| rest.split_once('/'))
        {
            refs.push(format!("refs/heads/{branch}"));
        }
        let mut held = Vec::new();
        for reference in refs {
            let tip = git
                .cmd(wt)
                .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
                .arg(format!("{reference}^{{commit}}"))
                .run_allow_fail()?;
            if !tip.success() {
                continue;
            }
            let met = git
                .cmd(wt)
                .args([
                    "merge-base",
                    "--all",
                    "--end-of-options",
                    "HEAD",
                    &tip.text(),
                ])
                .run_allow_fail()?;
            match met.code {
                Some(0) => held.extend(met.text().lines().map(|l| l.trim().to_owned())),
                // No common history.
                Some(1) => {}
                _ => return Err(command_error(&["merge-base"], &met)),
            }
        }
        held.sort();
        held.dedup();
        Ok(held)
    }

    fn commit_exists(git: &Git, wt: &Path, oid: &str) -> Result<bool> {
        Ok(git
            .cmd(wt)
            .args(["cat-file", "-e", &format!("{oid}^{{commit}}")])
            .run_allow_fail()?
            .success())
    }

    /// Records `base` as synced, unless the effective base already holds it: the base never
    /// moves back.
    fn record_synced_base(
        &self,
        git: &Git,
        rec: &WorktreeRecord,
        base: Option<&str>,
    ) -> Result<()> {
        let Some(base) = base else {
            return Ok(());
        };
        if git.is_ancestor(&rec.worktree_path, base, &self.effective_base(rec)?)? {
            return Ok(());
        }
        let worktree_id = &rec.worktree_id;
        self.mutate(|m| {
            let r = m
                .worktree_mut(worktree_id)
                .ok_or_else(|| GitError::NotFound(format!("worktree {worktree_id}")))?;
            // A retried merge of the same commit moves it to the end.
            r.synced_base_oids.retain(|oid| oid != base);
            r.synced_base_oids.push(base.to_owned());
            r.updated_at = tamma_core::now_rfc3339();
            Ok(())
        })
    }

    fn ensure_on_branch(git: &Git, wt: &Path, expected_branch: &str) -> Result<()> {
        let current = git
            .cmd(wt)
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .run_allow_fail()?;
        if !current.success() || current.text() != expected_branch {
            return Err(GitError::Conflict(
                "worktree is not on its managed branch".into(),
            ));
        }
        Ok(())
    }

    fn record_head(&self, worktree_id: &str, head: &str) -> Result<()> {
        self.mutate(|m| {
            let r = m
                .worktree_mut(worktree_id)
                .ok_or_else(|| GitError::NotFound(format!("worktree {worktree_id}")))?;
            r.head = Some(head.to_owned());
            r.generation += 1;
            r.updated_at = tamma_core::now_rfc3339();
            Ok(())
        })
    }

    /// `git` runs the fetch (a sync's is [`Workspace::guarded_git`]).
    fn fetch_and_resolve_base(&self, git: &Git, wt: &Path, base_ref: &str) -> Result<BaseTip> {
        // Known only from this computer's own refs.
        let unrecorded = |target: String| BaseTip {
            target,
            record: None,
        };
        let normalized = if base_ref.starts_with("refs/") {
            base_ref.to_owned()
        } else {
            let resolved = self.git.resolve_commit(wt, base_ref)?;
            match resolved.full_ref {
                Some(full) => full,
                // A commit id: nothing can move it.
                None => {
                    return Ok(BaseTip {
                        record: Some(resolved.oid.clone()),
                        target: resolved.oid,
                    })
                }
            }
        };

        if let Some(rest) = normalized.strip_prefix("refs/remotes/") {
            let Some((remote, remote_branch)) = rest.split_once('/') else {
                return Err(GitError::InvalidRef {
                    reference: normalized,
                    reason: "remote ref is missing branch name".into(),
                });
            };
            // Best-effort fetch: if offline, missing credentials, or the remote is unreachable,
            // fall back to the existing remote-tracking ref and only fail if nothing resolves.
            let fetched = self.fetch_remote_branch(git, wt, remote, remote_branch);
            let target = self.resolve_oid(wt, &normalized)?;
            return Ok(BaseTip {
                record: fetched.is_ok().then(|| target.clone()),
                target,
            });
        }

        if let Some(local_branch) = normalized.strip_prefix("refs/heads/") {
            if let Some((remote, remote_branch)) = self.remote_for_branch(wt, local_branch)? {
                let remote_ref = format!("refs/remotes/{remote}/{remote_branch}");
                let fetched = self.fetch_remote_branch(git, wt, &remote, &remote_branch);
                let remote_oid = self.resolve_oid(wt, &remote_ref).ok();
                let local_oid = self.resolve_oid(wt, &normalized).ok();
                // A local branch ahead of the remote is merged whole; only the remote's part
                // of it is recorded.
                let record = fetched.is_ok().then(|| remote_oid.clone()).flatten();
                let target = match (remote_oid, local_oid) {
                    (Some(r), Some(l)) => {
                        if l != r && self.git.is_ancestor(wt, &r, &l)? {
                            l
                        } else {
                            r
                        }
                    }
                    (Some(r), None) => r,
                    (None, Some(l)) => l,
                    (None, None) => self.resolve_oid(wt, &normalized)?,
                };
                return Ok(BaseTip { target, record });
            }
            let target = self.resolve_oid(wt, &normalized)?;
            return Ok(BaseTip {
                record: Some(target.clone()),
                target,
            });
        }

        self.resolve_oid(wt, &normalized).map(unrecorded)
    }

    fn remote_for_branch(&self, wt: &Path, branch: &str) -> Result<Option<(String, String)>> {
        let configured_remote = self
            .git
            .cmd(wt)
            .args(["config", "--get", &format!("branch.{branch}.remote")])
            .run_allow_fail()?;
        if configured_remote.success() {
            let remote = configured_remote.text();
            if !remote.is_empty() && remote != "." {
                let merge_cfg = self
                    .git
                    .cmd(wt)
                    .args(["config", "--get", &format!("branch.{branch}.merge")])
                    .run_allow_fail()?;
                let remote_branch = if merge_cfg.success() {
                    let raw = merge_cfg.text();
                    raw.strip_prefix("refs/heads/").unwrap_or(&raw).to_owned()
                } else {
                    branch.to_owned()
                };
                return Ok(Some((remote, remote_branch)));
            }
        }
        let has_origin = self
            .git
            .cmd(wt)
            .args(["remote", "get-url", "origin"])
            .run_allow_fail()?
            .success();
        if has_origin {
            return Ok(Some(("origin".to_owned(), branch.to_owned())));
        }
        Ok(None)
    }

    pub(crate) fn fetch_remote_branch(
        &self,
        git: &Git,
        wt: &Path,
        remote: &str,
        remote_branch: &str,
    ) -> Result<()> {
        if remote.is_empty()
            || remote_branch.is_empty()
            || remote.starts_with('-')
            || remote_branch.starts_with('-')
        {
            return Err(GitError::InvalidRef {
                reference: format!("{remote}/{remote_branch}"),
                reason: "invalid remote or branch name".into(),
            });
        }
        let refspec = format!("+refs/heads/{remote_branch}:refs/remotes/{remote}/{remote_branch}");
        // The repository this fetch writes to, as `git` sees it (pinned, when it is).
        let repo = crate::repo_lock::RepoIdentity::discover(git, wt)?;
        let _fetching = self.fetch_locks.lock(&repo);
        git.cmd(wt)
            .args(["fetch", "--no-tags", "--", remote, &refspec])
            .run()?;
        Ok(())
    }

    fn resolve_oid(&self, wt: &Path, reference: &str) -> Result<String> {
        let out = self
            .git
            .cmd(wt)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{reference}^{{commit}}"))
            .run()?;
        let oid = out.text();
        if !is_full_oid(&oid) {
            return Err(GitError::InvalidRef {
                reference: reference.to_owned(),
                reason: "resolved to an unexpected object id".into(),
            });
        }
        Ok(oid)
    }

    fn resolve_tree(&self, wt: &Path, commit: &str) -> Result<String> {
        let out = self
            .git
            .cmd(wt)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{commit}^{{tree}}"))
            .run()?;
        let oid = out.text();
        if !is_full_oid(&oid) {
            return Err(GitError::Conflict("failed to resolve tree oid".into()));
        }
        Ok(oid)
    }
}
