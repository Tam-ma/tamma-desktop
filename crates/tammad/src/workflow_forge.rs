//! Publish the reviewed checkpoint. The merge target and object are pinned before review.
use std::sync::{Arc, OnceLock, Weak};

use serde_json::{json, Value};
use tamma_connectors::Connectors;
use tamma_git::{repo_lock::RepoIdentity, GitError, Workspace};
use tamma_workflows::ports::{EffectRequest, Forge, PortError};

#[derive(Debug)]
pub(crate) struct WorkflowForge {
    pub workspace: Arc<Workspace>,
    pub connectors: Arc<OnceLock<Weak<Connectors>>>,
}

fn git_error(e: GitError) -> PortError {
    PortError::fatal(e.to_string())
}

impl Forge for WorkflowForge {
    fn skip(&self, req: &EffectRequest) -> Result<Option<Value>, PortError> {
        if matches!(
            req.action_key.as_str(),
            "effect:git.push" | "effect:forge.pr.create"
        ) {
            let repo = req
                .repo_path
                .as_ref()
                .ok_or_else(|| PortError::fatal("missing project folder"))?;
            if self
                .workspace
                .git()
                .cmd(repo)
                .arg("remote")
                .run()
                .map_err(git_error)?
                .text()
                .is_empty()
                || req
                    .previous
                    .as_ref()
                    .is_some_and(|v| v["reason"] == "skipped — no remote")
            {
                return Ok(Some(
                    json!({"mode":"local", "skipped":req.action_key, "reason":"skipped — no remote"}),
                ));
            }
        }
        Ok(None)
    }

    fn reconcile(&self, _: &str) -> Option<Value> {
        // Dispatches below use the immutable checkpoint oid and stable connector command id.
        None
    }

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        let repo = req
            .repo_path
            .as_ref()
            .ok_or_else(|| PortError::fatal("missing project folder"))?;
        let ws = &self.workspace;
        let git = ws.git();
        let identity = RepoIdentity::discover(git, repo).map_err(git_error)?;
        let _guard = ws.locks().lock(&identity);
        let wt_id = req
            .worktree_id
            .as_deref()
            .ok_or_else(|| PortError::fatal("missing implementation worktree"))?;
        let record = ws.get(wt_id).map_err(git_error)?;
        let wt = ws.active_path(wt_id).map_err(git_error)?;
        if record.workflow_id != req.workflow_id || record.repo_common_dir != identity.common_dir {
            return Err(PortError::fatal(
                "worktree does not belong to this project and workflow",
            ));
        }
        let branch = record
            .branch
            .as_deref()
            .ok_or_else(|| PortError::fatal("worktree has no branch"))?;
        let base = req
            .base_branch
            .as_deref()
            .and_then(|b| b.strip_prefix("refs/heads/"))
            .ok_or_else(|| PortError::fatal("local integration requires a named base branch"))?;
        let head = req
            .head
            .as_deref()
            .filter(|h| tamma_git::runner::is_full_oid(h))
            .ok_or_else(|| PortError::fatal("missing reviewed commit"))?;
        if git
            .cmd(&wt)
            .args(["symbolic-ref", "HEAD"])
            .run()
            .map_err(git_error)?
            .text()
            != branch
        {
            return Err(PortError::fatal(
                "implementation worktree switched branches",
            ));
        }
        if matches!(
            req.action_key.as_str(),
            "effect:git.push" | "effect:forge.pr.merge"
        ) {
            // Advance from the sealed checkout only if its worktree and index still match review.
            // Advance only that branch, using compare-and-swap, then align its index.
            if git.head(&wt).map_err(git_error)?.as_deref() != Some(head) {
                let tree = git
                    .cmd(&wt)
                    .args(["rev-parse", &format!("{head}^{{tree}}")])
                    .run()
                    .map_err(git_error)?
                    .text();
                let current = ws.snapshot(&wt).map_err(git_error)?;
                let checkpoint = ws
                    .checkpoints(wt_id)
                    .into_iter()
                    .filter_map(|cp| cp.after)
                    .find(|snap| {
                        snap.tree == tree
                            && snap.head == current.head
                            && snap.index_tree == current.index_tree
                    });
                if current.tree != tree
                    || current.conflicted
                    || !current.skipped.is_empty()
                    || checkpoint.is_none()
                {
                    return Err(PortError::fatal(format!(
                        "The checkout changed after review. Your work is at {}.",
                        wt.display()
                    )));
                }
                let parent = current
                    .head
                    .ok_or_else(|| PortError::fatal("Missing worktree HEAD"))?;
                git.cmd(&wt)
                    .args(["update-ref", branch, head, &parent])
                    .run()
                    .map_err(git_error)?;
                git.cmd(&wt)
                    .args(["read-tree", head])
                    .run()
                    .map_err(git_error)?;
            }
        }
        if req.action_key == "effect:forge.pr.merge" {
            let target = git
                .cmd(repo)
                .args(["symbolic-ref", "--short", "HEAD"])
                .run()
                .map_err(git_error)?
                .text();
            if target != base {
                return Err(PortError::fatal(format!(
                    "check out the pinned base branch {base} to merge locally"
                )));
            }
            git.cmd(repo)
                .args(["merge", "--ff-only", head])
                .run()
                .map_err(git_error)?;
            return Ok(
                json!({"worktree_id":wt_id, "worktree_path":wt, "merged": true, "mode": "local", "base": base, "head": head}),
            );
        }
        // A later binding change must never publish a PR for an unpushed branch.
        let push = req
            .previous
            .as_ref()
            .filter(|_| req.action_key == "effect:forge.pr.create");
        if push.is_some_and(|v| v["mode"] == "local") {
            return Ok(
                json!({"mode":"local","skipped":req.action_key,"reason":"push was local only"}),
            );
        }
        let remote = git
            .cmd(repo)
            .args(["remote", "get-url", "--push", "origin"])
            .run_allow_fail()
            .map_err(git_error)?;
        let origin = remote.text();
        let slug = origin
            .strip_prefix("https://github.com/")
            .or_else(|| origin.strip_prefix("git@github.com:"))
            .map(|s| s.trim_end_matches(".git"));
        let svc = self.connectors.get().and_then(Weak::upgrade);
        let binding = if let (Some(svc), Some(slug)) = (&svc, slug) {
            let result = svc
                .call(
                    "connector.account.list",
                    "workflow",
                    json!({"kind": "github"}),
                )
                .map_err(|e| PortError::fatal(e.to_string()))?;
            result["bindings"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|b| {
                    b["scope_kind"] == "project"
                        && b["scope_id"] == req.project_id
                        && b["purpose"] == "forge"
                })
                .and_then(|b| {
                    result["accounts"]
                        .as_array()?
                        .iter()
                        .find(|a| a["account_id"] == b["account_id"])
                })
                .and_then(|a| a["account_id"].as_str())
                .map(|id| (svc, slug, id.to_owned()))
        } else {
            None
        };
        if let Some(pushed) = push.filter(|v| v["mode"] == "github") {
            if !binding.as_ref().is_some_and(|(_, slug, id)| {
                pushed["repo"] == *slug && pushed["account_id"] == *id && pushed["head"] == head
            }) {
                return Err(PortError::fatal(
                    "GitHub binding or target changed since push",
                ));
            }
        }
        let Some((svc, slug, account)) = binding else {
            return Ok(
                json!({"mode": "local", "skipped": req.action_key, "reason": "no GitHub origin with a project-bound GitHub account", "head": head}),
            );
        };
        match req.action_key.as_str() {
            "effect:git.push" => {
                svc.push_workflow_branch(&account,slug,&wt,branch,head,base).map_err(|e| PortError::fatal(e.to_string()))?;
                Ok(json!({"mode": "github", "repo":slug, "account_id":account, "pushed": branch, "head": head}))
            }
            "effect:forge.pr.create" => svc.call("forge.pr.create", "workflow", json!({
                "account_id": account, "repo": slug, "head": branch.trim_start_matches("refs/heads/"),
                "base": base, "title": req.title, "confirmed": true, "command_id": req.effect_key,
            })).map_err(|e| PortError::fatal(e.to_string())),
            _ => Err(PortError::fatal("unknown workflow forge effect")),
        }
    }
}
