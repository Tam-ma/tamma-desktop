//! Publish the reviewed checkpoint. The merge target and object are pinned before review.
use std::sync::{Arc, OnceLock, Weak};

use serde_json::{json, Value};
use tamma_connectors::Connectors;
use tamma_git::{repo_lock::RepoIdentity, GitError, Landing, RootUpdate, Workspace};
use tamma_workflows::ports::{EffectRequest, Forge, PortError, StaleEdit, StaleEditRequest};

#[derive(Debug)]
pub(crate) struct WorkflowForge {
    pub workspace: Arc<Workspace>,
    pub connectors: Arc<OnceLock<Weak<Connectors>>>,
}

/// Whether the project at `repo` has a git remote. A repository git cannot read (git missing,
/// a moved folder, an ownership refusal) is an error, never "no remote": a run must not take
/// the local fallback because of it.
pub(crate) fn has_git_remote(
    git: &tamma_git::Git,
    repo: &std::path::Path,
) -> Result<bool, GitError> {
    Ok(!git.cmd(repo).arg("remote").run()?.text().is_empty())
}

fn git_error(e: GitError) -> PortError {
    match &e {
        // The staged-secret guard: its code, step and counts (never a name).
        GitError::SecretBlocked(b) => PortError {
            reason: Some(tamma_git::hygiene::BLOCKED_SECRET_CODE.into()),
            message: e.to_string(),
            retryable: false,
            outcome_unknown: false,
            data: Some(b.data()),
        },
        _ => PortError::fatal(e.to_string()),
    }
}

fn connector_error(e: tamma_connectors::ConnectorError) -> PortError {
    let blocked = e.stable_code() == Some(tamma_git::hygiene::BLOCKED_SECRET_CODE);
    PortError {
        reason: e.stable_code().map(str::to_owned),
        message: e.to_string(),
        retryable: false,
        outcome_unknown: !blocked && e.is_uncertain(),
        data: blocked.then(|| e.data.clone()).flatten(),
    }
}

/// The connector, the project's GitHub repository, its bound account and the pull request
/// number a stale edit names.
type StaleTarget = (Arc<Connectors>, String, String, u64);

impl WorkflowForge {
    /// Where a stale edit goes: only a pull request in the project's own `origin` GitHub
    /// repository, through the project-bound account. Never a push: nothing in the history
    /// moves.
    fn stale_target(&self, req: &StaleEditRequest) -> Result<StaleTarget, PortError> {
        let repo = req
            .repo_path
            .as_ref()
            .ok_or_else(|| PortError::fatal("missing project folder"))?;
        let Some((svc, slug, account)) = self.github_binding(repo, &req.project_id)? else {
            return Err(PortError::fatal(
                "no GitHub origin with a project-bound GitHub account",
            ));
        };
        let (target, number) = req.edit.pull_request();
        if !target.eq_ignore_ascii_case(&slug) {
            return Err(PortError::fatal(
                "the pull request is not in this project's GitHub repository",
            ));
        }
        Ok((svc, slug, account, number))
    }

    /// The project's GitHub origin and its project-bound GitHub account, when work lands there.
    fn github_binding(
        &self,
        repo: &std::path::Path,
        project_id: &str,
    ) -> Result<Option<(Arc<Connectors>, String, String)>, PortError> {
        if !self.is_git_repo(repo)? {
            return Ok(None);
        }
        let git = self.workspace.git();
        let remotes = git.cmd(repo).arg("remote").run().map_err(git_error)?.text();
        if !remotes.lines().any(|r| r.trim() == "origin") {
            return Ok(None);
        }
        // Exactly one push URL, or nothing is pushed (fail closed).
        let origin = tamma_git::hygiene::push_url(git, repo, "origin").map_err(git_error)?;
        let Some(slug) = origin
            .strip_prefix("https://github.com/")
            .or_else(|| origin.strip_prefix("git@github.com:"))
            .or_else(|| origin.strip_prefix("ssh://git@github.com/"))
            .map(|s| s.trim_end_matches(".git").to_owned())
        else {
            return Ok(None);
        };
        let Some(svc) = self.connectors.get().and_then(Weak::upgrade) else {
            return Ok(None);
        };
        let result = svc
            .call(
                "connector.account.list",
                "workflow",
                json!({"kind": "github"}),
            )
            .map_err(connector_error)?;
        let account = result["bindings"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| {
                b["scope_kind"] == "project"
                    && b["scope_id"] == project_id
                    && b["purpose"] == "forge"
            })
            .and_then(|b| {
                result["accounts"]
                    .as_array()?
                    .iter()
                    .find(|a| a["account_id"] == b["account_id"])
            })
            .and_then(|a| a["account_id"].as_str())
            .map(str::to_owned);
        Ok(account.map(|id| (svc, slug, id)))
    }

    /// Returns `Ok(true)` if `repo` is a readable git repository, `Ok(false)` ONLY when `repo`
    /// is an existing directory with no `.git` entry that git explicitly reports is not a git
    /// repository, and `Err(...)` for any other failure (missing/moved folder, ownership or
    /// permission refusal, corrupt `.git` directory/file — including a damaged nested `.git`
    /// inside a healthy parent repository — or git execution failure) so callers fail closed.
    fn is_git_repo(&self, repo: &std::path::Path) -> Result<bool, PortError> {
        check_is_git_repo(self.workspace.git(), repo)
    }
}

/// Shared fail-closed git repository check used by both `WorkflowForge` and `brain_exec`.
pub(crate) fn check_is_git_repo(
    git: &tamma_git::Git,
    repo: &std::path::Path,
) -> Result<bool, PortError> {
    let has_dot_git = repo.join(".git").symlink_metadata().is_ok();
    match git.cmd(repo).args(["rev-parse", "--git-dir"]).run() {
        Ok(_) => {
            if has_dot_git {
                // When the folder has its own `.git` entry (directory, worktree file, or
                // submodule file), git must resolve this folder itself as the repository
                // top-level — never walk past a damaged nested `.git` to a parent repo.
                let toplevel = git
                    .cmd(repo)
                    .args(["rev-parse", "--show-toplevel"])
                    .run()
                    .map_err(git_error)?
                    .text();
                let top = std::path::Path::new(toplevel.trim());
                if !same_real_path(top, repo) {
                    return Err(PortError::fatal(
                        "this project's .git entry is damaged or resolves to a different repository",
                    ));
                }
            }
            Ok(true)
        }
        Err(e) => {
            let msg = e.to_string().to_ascii_lowercase();
            if repo.is_dir() && !has_dot_git && msg.contains("not a git repository") {
                Ok(false)
            } else {
                Err(git_error(e))
            }
        }
    }
}

impl WorkflowForge {}

fn same_real_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    let (Ok(ca), Ok(cb)) = (
        tamma_core::paths::canonicalize(a),
        tamma_core::paths::canonicalize(b),
    ) else {
        return false;
    };
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        ca == cb
    }
}

impl Forge for WorkflowForge {
    fn try_lands_remotely(
        &self,
        project_id: &str,
        repo: &std::path::Path,
    ) -> Result<bool, PortError> {
        Ok(self.github_binding(repo, project_id)?.is_some())
    }

    fn try_has_remote(&self, repo: &std::path::Path) -> Result<bool, PortError> {
        if !self.is_git_repo(repo)? {
            return Ok(false);
        }
        has_git_remote(self.workspace.git(), repo).map_err(git_error)
    }

    fn check_push_target(
        &self,
        project_id: &str,
        repo: &std::path::Path,
    ) -> Result<tamma_workflows::ports::PushTargetCheck, PortError> {
        use tamma_workflows::ports::PushTargetCheck;
        if let Some(svc) = self.connectors.get().and_then(Weak::upgrade) {
            if svc
                .is_project_local_only(project_id)
                .map_err(connector_error)?
            {
                return Ok(PushTargetCheck::LocalOnly);
            }
        }
        if !self.is_git_repo(repo)? {
            return Ok(PushTargetCheck::NoTarget);
        }
        let Some((svc, slug, _account)) = self.github_binding(repo, project_id)? else {
            return Ok(PushTargetCheck::NoTarget);
        };
        if let Some(confirmed) = svc
            .confirmed_project_repo(project_id)
            .map_err(connector_error)?
        {
            if confirmed.host.eq_ignore_ascii_case("github.com")
                && confirmed.repo.eq_ignore_ascii_case(&slug)
            {
                return Ok(PushTargetCheck::Confirmed(slug));
            }
        }
        Ok(PushTargetCheck::Unconfirmed {
            host: "github.com".to_owned(),
            repo: slug,
        })
    }

    fn live_github_push_target(
        &self,
        project_id: &str,
        repo: &std::path::Path,
    ) -> Result<Option<(String, String)>, PortError> {
        if !self.is_git_repo(repo)? {
            return Ok(None);
        }
        let Some((_svc, slug, _account)) = self.github_binding(repo, project_id)? else {
            return Ok(None);
        };
        Ok(Some(("github.com".to_owned(), slug)))
    }

    fn unconfirmed_push_target(
        &self,
        project_id: &str,
        repo: &std::path::Path,
    ) -> Result<Option<(String, String)>, PortError> {
        // Folders that are not git repositories have no remote to confirm.
        if !self.is_git_repo(repo)? {
            return Ok(None);
        }
        let Some((svc, slug, _account)) = self.github_binding(repo, project_id)? else {
            return Ok(None);
        };
        if svc
            .is_project_local_only(project_id)
            .map_err(connector_error)?
        {
            return Ok(None);
        }
        if let Some(confirmed) = svc
            .confirmed_project_repo(project_id)
            .map_err(connector_error)?
        {
            if confirmed.host.eq_ignore_ascii_case("github.com")
                && confirmed.repo.eq_ignore_ascii_case(&slug)
            {
                return Ok(None);
            }
        }
        Ok(Some(("github.com".to_owned(), slug)))
    }

    fn is_project_local_only(&self, project_id: &str) -> Result<bool, PortError> {
        let Some(svc) = self.connectors.get().and_then(Weak::upgrade) else {
            return Ok(false);
        };
        svc.is_project_local_only(project_id)
            .map_err(connector_error)
    }

    fn confirm_project_repo(
        &self,
        project_id: &str,
        host: &str,
        repo: &str,
        principal: &str,
    ) -> Result<(), PortError> {
        let Some(svc) = self.connectors.get().and_then(Weak::upgrade) else {
            return Err(PortError::fatal("connector service is not available"));
        };
        svc.call(
            "connector.project_repo.confirm",
            principal,
            json!({"project_id": project_id, "host": host, "repo": repo}),
        )
        .map(|_| ())
        .map_err(connector_error)
    }

    fn set_project_local_only(
        &self,
        project_id: &str,
        local_only: bool,
        principal: &str,
    ) -> Result<(), PortError> {
        let Some(svc) = self.connectors.get().and_then(Weak::upgrade) else {
            return Err(PortError::fatal("connector service is not available"));
        };
        svc.call(
            "connector.project_local_only.set",
            principal,
            json!({"project_id": project_id, "local_only": local_only}),
        )
        .map(|_| ())
        .map_err(connector_error)
    }

    /// One stale-item edit through the project's GitHub connector (see [`Self::stale_target`]).
    /// The connector reads the pull request first and writes only when it still needs the
    /// change, edits a description only on a pull request it opened, and replays its receipt
    /// for a repeated effect key.
    fn edit_stale(&self, req: &StaleEditRequest) -> Result<Value, PortError> {
        let (svc, slug, account, number) = self.stale_target(req)?;
        let mut params = match &req.edit {
            StaleEdit::PrBody { from, to, .. } => json!({"replace": {"from": from, "to": to}}),
            StaleEdit::PrLabel { remove, add, .. } => {
                json!({"remove": [remove], "add": add.iter().collect::<Vec<_>>()})
            }
        };
        params["account_id"] = json!(account);
        params["project_id"] = json!(req.project_id);
        params["repo"] = json!(slug);
        params["number"] = json!(number);
        params["command_id"] = json!(req.effect_key);
        // The workflow's action gate allowed this edit (its level, or the person's answer).
        params["confirmed"] = json!(true);
        // In-process only: these are not RPC methods.
        let out = match &req.edit {
            StaleEdit::PrBody { .. } => svc.workflow_pr_edit(params),
            StaleEdit::PrLabel { .. } => svc.workflow_pr_labels(params),
        }
        .map_err(connector_error)?;
        Ok(json!({"mode": "github", "changed": out["changed"].as_bool().unwrap_or(true)}))
    }

    /// From the connector's create receipts only (a pull request it only adopted does not
    /// count); at edit time the connector also checks the live author and branches.
    fn pr_opened_by_tamma(&self, req: &StaleEditRequest) -> Result<bool, PortError> {
        let (svc, slug, account, number) = self.stale_target(req)?;
        svc.pr_created_here(&account, &slug, number)
            .map_err(connector_error)
    }

    fn skip(&self, req: &EffectRequest) -> Result<Option<Value>, PortError> {
        if matches!(
            req.action_key.as_str(),
            "effect:git.push" | "effect:forge.pr.create"
        ) {
            if self.is_project_local_only(&req.project_id).unwrap_or(false)
                || req
                    .previous
                    .as_ref()
                    .is_some_and(|v| v["reason"] == "work_only_on_this_computer")
            {
                return Ok(Some(json!({
                    "mode": "local",
                    "skipped": req.action_key,
                    "reason": "work_only_on_this_computer"
                })));
            }
            let repo = req
                .repo_path
                .as_ref()
                .ok_or_else(|| PortError::fatal("missing project folder"))?;
            if !has_git_remote(self.workspace.git(), repo).map_err(git_error)?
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

    fn reconcile(&self, effect_key: &str) -> Option<Value> {
        let svc = self.connectors.get().and_then(Weak::upgrade)?;
        let mut val = svc.reconcile_workflow_effect(effect_key)?;
        if let (Some(workflow_id), Some(obj)) = (effect_key.split(':').next(), val.as_object_mut())
        {
            if let Ok(records) = self.workspace.list(None) {
                if let Some(rec) = records.into_iter().find(|r| r.workflow_id == workflow_id) {
                    obj.entry("worktree_id".to_owned())
                        .or_insert_with(|| json!(rec.worktree_id));
                    obj.entry("worktree_path".to_owned())
                        .or_insert_with(|| json!(rec.worktree_path.display().to_string()));
                    let requested = rec
                        .resolved_base_ref
                        .as_deref()
                        .unwrap_or(&rec.requested_base_ref);
                    let base = requested.strip_prefix("refs/heads/").unwrap_or(requested);
                    if !base.is_empty() && base != "HEAD" {
                        obj.entry("base".to_owned()).or_insert_with(|| json!(base));
                    }
                    if !obj.contains_key("head") {
                        if let Ok(Some(head)) = self.workspace.git().head(&rec.worktree_path) {
                            obj.insert("head".into(), json!(head));
                        }
                    }
                }
            }
        }
        Some(val)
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
        // `-q`: a detached HEAD prints nothing and exits 1, rather than git's own error.
        let on = git
            .cmd(&wt)
            .args(["symbolic-ref", "-q", "HEAD"])
            .run_allow_fail()
            .map_err(git_error)?
            .text();
        if on.is_empty() {
            return Err(PortError::fatal(
                "implementation worktree is on a detached HEAD, not the run's branch",
            ));
        }
        if on != branch {
            return Err(PortError::fatal(
                "implementation worktree switched branches",
            ));
        }
        // The run worktree's own git: its settings as recorded, no hook, no filter.
        let guarded = ws.guarded_git(&record).map_err(git_error)?;
        if req.action_key == "effect:git.push" {
            // Every commit the push would carry over the base goes through the staged-secret
            // guard before the run's branch moves (the push itself checks again, against what
            // the remote has).
            let base_tip = guarded
                .resolve_commit(&wt, &format!("refs/heads/{base}"))
                .ok()
                .map(|r| r.oid);
            tamma_git::hygiene::range_changes(&guarded, &wt, base_tip.as_deref(), head)
                .and_then(|set| tamma_git::hygiene::guard(&set, tamma_git::hygiene::Guarded::Push))
                .map_err(git_error)?;
        }
        let parent = if matches!(
            req.action_key.as_str(),
            "effect:git.push" | "effect:forge.pr.merge" | "effect:git.merge.base"
        ) && guarded.head(&wt).map_err(git_error)?.as_deref() != Some(head)
        {
            // Validate the sealed checkout before publishing its pinned commit.
            let tree = guarded
                .cmd(&wt)
                .args(["rev-parse", &format!("{head}^{{tree}}")])
                .run()
                .map_err(git_error)?
                .text();
            let current = ws.snapshot_with_git(&guarded, &wt).map_err(git_error)?;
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
            Some(
                current
                    .head
                    .ok_or_else(|| PortError::fatal("Missing worktree HEAD"))?,
            )
        } else {
            None
        };
        let advance_branch = || -> Result<(), PortError> {
            // Advance only the run branch, using compare-and-swap, then align its index.
            if let Some(parent) = parent.as_deref() {
                guarded
                    .cmd(&wt)
                    .args(["update-ref", branch, head, parent])
                    .run()
                    .map_err(git_error)?;
                guarded
                    .cmd(&wt)
                    .args(["read-tree", head])
                    .run()
                    .map_err(git_error)?;
            }
            Ok(())
        };
        // A merge whose previous output is a pull request merges that PR on the forge.
        let pr_prev = req.previous.as_ref().filter(|v| {
            req.action_key == "effect:forge.pr.merge"
                && (v["mode"] == "github" || v["pr"]["number"].as_u64().is_some())
        });
        if (req.action_key == "effect:forge.pr.merge" && pr_prev.is_none())
            || req.action_key == "effect:git.merge.base"
        {
            // Never merge into the starting branch when the repository has ANY remote (or when
            // remote presence cannot be verified): offline, signed-out, or unbound repos keep
            // the work on Tamma's branch so it can be pushed/PR'd once connected.
            let has_remote = has_git_remote(&guarded, repo).unwrap_or(true);
            if has_remote {
                advance_branch()?;
                let short_branch = branch.trim_start_matches("refs/heads/");
                let message = format!(
                    "Not merged into {base}: this repository has a remote, so changes are not merged directly into your local starting branch. Your work stays on branch `{short_branch}` — sign in or connect your repository remote and try again to open a pull request."
                );
                return Ok(json!({
                    "worktree_id": wt_id,
                    "worktree_path": wt,
                    "merged": false,
                    "mode": "remote_present",
                    "remote_present": true,
                    "base": base,
                    "head": head,
                    "branch": short_branch,
                    "ready_to_merge": true,
                    "message": message,
                }));
            }
            // The base ref moves only when nothing has it checked out. The one write in the
            // person's checkout (#217): when the merge gate allowed the merge and the
            // project root has the base checked out, clean, the root fast-forwards with
            // `git merge --ff-only`. Otherwise the work waits on its own branch.
            let (landing, root) = if req.merge_allowed {
                ws.land_local_into_root(repo, base, head)
            } else {
                ws.land_local(repo, base, head).map(|l| (l, None))
            }
            .map_err(git_error)?;
            advance_branch()?;
            let mut out = json!({"worktree_id":wt_id, "worktree_path":wt, "merged": landing == Landing::Merged, "mode": "local", "base": base, "head": head});
            if let Some(root) = root {
                out["root_fast_forward"] = root.to_json();
            }
            if landing == Landing::ReadyToMerge {
                let mut message = tamma_git::ready_to_merge_message(branch, base);
                if let Some(RootUpdate::Blocked(why)) = root {
                    message = format!("{message} (Not merged automatically: {}.)", why.reason());
                }
                out["ready_to_merge"] = json!(true);
                out["branch"] = json!(branch.trim_start_matches("refs/heads/"));
                out["message"] = json!(message);
            }
            return Ok(out);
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
        let binding = self.github_binding(repo, &req.project_id)?;
        if let Some(pushed) = push.filter(|v| v["mode"] == "github") {
            if !binding.as_ref().is_some_and(|(_, slug, id)| {
                pushed["repo"] == *slug && pushed["account_id"] == *id && pushed["head"] == head
            }) {
                return Err(PortError::fatal(
                    "GitHub binding or target changed since push",
                ));
            }
        }
        if let Some(prev) = pr_prev {
            advance_branch()?;
            let Some((svc, slug, account)) = binding else {
                return Err(PortError::fatal(
                    "GitHub binding is required to merge a pull request",
                ));
            };
            if let Some(prev_repo) = prev["repo"].as_str() {
                if prev_repo != slug {
                    return Err(PortError::fatal(
                        "GitHub repository changed since pull request creation",
                    ));
                }
            }
            if let Some(prev_account) = prev["account_id"].as_str() {
                if prev_account != account {
                    return Err(PortError::fatal(
                        "GitHub account binding changed since pull request creation",
                    ));
                }
            }
            let pr_number = prev["pr"]["number"]
                .as_u64()
                .ok_or_else(|| PortError::fatal("missing pull request number to merge"))?;
            let merged = svc
                .call(
                    "forge.pr.merge",
                    "workflow",
                    json!({
                        "account_id": account,
                        "project_id": req.project_id,
                        "run_id": req.workflow_id,
                        "repo": slug,
                        "number": pr_number,
                        "expected_head_sha": head,
                        "confirmed": true,
                        "command_id": req.effect_key,
                    }),
                )
                .map_err(connector_error)?;
            // Reconcile the local connector PR cache from the forge after merging.
            let fresh_pr = svc
                .call(
                    "forge.pr.read",
                    "workflow",
                    json!({
                        "account_id": account,
                        "project_id": req.project_id,
                        "run_id": req.workflow_id,
                        "repo": slug,
                        "number": pr_number,
                        "refresh": true,
                    }),
                )
                .inspect_err(|e| {
                    tracing::warn!(error = %e, pr_number, "could not re-read the PR after merging")
                })
                .ok()
                .and_then(|v| v.get("pr").cloned())
                .unwrap_or_else(|| merged["pr"].clone());
            return Ok(json!({
                "mode": "github",
                "repo": slug,
                "account_id": account,
                "pr_number": pr_number,
                "merged": merged["merged"],
                "merge_sha": merged["merge_sha"],
                "already_merged": merged["already_merged"],
                "pr": fresh_pr,
                "worktree_id": wt_id,
                "worktree_path": wt,
                "base": base,
                "head": head,
            }));
        }
        let Some((svc, slug, account)) = binding else {
            if req.action_key == "effect:git.push" {
                advance_branch()?;
            }
            return Ok(
                json!({"mode": "local", "skipped": req.action_key, "reason": "no GitHub origin with a project-bound GitHub account", "head": head}),
            );
        };
        match req.action_key.as_str() {
            "effect:git.push" => {
                svc.push_workflow_branch(
                    &account,
                    &req.project_id,
                    Some(&req.workflow_id),
                    &slug,
                    &guarded,
                    &wt,
                    branch,
                    head,
                    base,
                )
                .map_err(connector_error)?;
                // The connector checks the advertised range, which can differ from the
                // local base range. A blocked push leaves the run branch at its old tip.
                advance_branch()?;
                Ok(
                    json!({"mode": "github", "repo":slug, "account_id":account, "pushed": branch, "head": head}),
                )
            }
            "effect:forge.pr.create" => {
                let mut created = svc
                    .call(
                        "forge.pr.create",
                        "workflow",
                        json!({
                            "account_id": account,
                            "project_id": req.project_id,
                            "run_id": req.workflow_id,
                            "repo": slug,
                            "head": branch.trim_start_matches("refs/heads/"),
                            "base": base,
                            "title": req.title,
                            "confirmed": true,
                            "command_id": req.effect_key,
                        }),
                    )
                    .map_err(connector_error)?;
                let returned_sha = created
                    .pointer("/pr/head_sha")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                if returned_sha.is_empty() || !returned_sha.eq_ignore_ascii_case(head) {
                    return Err(PortError::fatal(format!(
                        "Pull request head commit ({}) does not match the reviewed commit ({head}). Not marking delivery complete; the remote branch may have been updated by another commit.",
                        if returned_sha.is_empty() {
                            "unknown"
                        } else {
                            returned_sha
                        }
                    )));
                }
                if let Some(obj) = created.as_object_mut() {
                    obj.insert("mode".into(), json!("github"));
                    obj.insert("repo".into(), json!(slug));
                    obj.insert("account_id".into(), json!(account));
                    obj.insert("head".into(), json!(head));
                }
                Ok(created)
            }
            _ => Err(PortError::fatal("unknown workflow forge effect")),
        }
    }
}

#[cfg(test)]
mod tests {
    mod effect_receipts;
    use super::*;
    use std::path::PathBuf;
    use tamma_connectors::http::{HttpRequest, HttpResponse, HttpTransport, TransportError};
    use tamma_connectors::testing::FakeProviders;
    use tamma_connectors::vault::MemoryVault;
    use tamma_connectors::{ConnectorsConfig, Decision, Governance};
    use tamma_git::{CheckoutMode, CreateRequest, WorkspaceConfig};

    /// `has_git_remote` tells a remote from none, and a folder git cannot read is an error
    /// (never "no remote").
    #[test]
    fn has_git_remote_reports_a_remote_none_or_an_error() {
        let git = tamma_git::Git::system().unwrap();
        let repo = tempfile::tempdir().unwrap();
        git.cmd(repo.path()).args(["init", "-q"]).run().unwrap();
        assert!(!has_git_remote(&git, repo.path()).unwrap());
        git.cmd(repo.path())
            .args(["remote", "add", "origin", "/nowhere/origin.git"])
            .run()
            .unwrap();
        assert!(has_git_remote(&git, repo.path()).unwrap());
        let not_a_repo = tempfile::tempdir().unwrap();
        assert!(has_git_remote(&git, not_a_repo.path()).is_err());
        assert!(has_git_remote(&git, &not_a_repo.path().join("missing")).is_err());
    }

    #[derive(Debug)]
    struct AllowAll;
    impl Governance for AllowAll {
        fn decide(&self, _: &str) -> Decision {
            Decision::Automated
        }
    }

    struct PrModeFixture {
        _dir: tempfile::TempDir,
        repo: PathBuf,
        ws: Arc<Workspace>,
        _svc: Arc<Connectors>,
        fake: Arc<FakeProviders>,
        forge: WorkflowForge,
        wt_id: String,
        branch: String,
        base_oid: String,
        head_oid: String,
        pr_reads_fail_after_merge: Arc<std::sync::atomic::AtomicBool>,
    }

    #[derive(Debug)]
    struct ForgeTransport {
        fake: Arc<FakeProviders>,
        advertised_base: String,
        /// Once set, GitHub refuses every pull-request read after a merge has gone through.
        pr_reads_fail_after_merge: Arc<std::sync::atomic::AtomicBool>,
        merged: std::sync::atomic::AtomicBool,
    }

    impl HttpTransport for ForgeTransport {
        fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            if req.url.ends_with("/info/refs?service=git-receive-pack") {
                let line = format!("{} refs/heads/main\n", self.advertised_base);
                return Ok(HttpResponse::new(
                    200,
                    format!("{:04x}{line}0000", line.len() + 4).into_bytes(),
                ));
            }
            assert!(
                !req.url.ends_with("/git-receive-pack"),
                "blocked push sent a pack"
            );
            use std::sync::atomic::Ordering;
            if req.method == "GET"
                && req.url.contains("/pulls/")
                && self.merged.load(Ordering::SeqCst)
                && self.pr_reads_fail_after_merge.load(Ordering::SeqCst)
            {
                return Ok(HttpResponse::new(503, b"{}".to_vec()));
            }
            let res = self.fake.send(req)?;
            if req.method == "PUT" && req.url.ends_with("/merge") {
                self.merged.store(true, Ordering::SeqCst);
            }
            Ok(res)
        }
    }

    fn setup_pr_mode() -> PrModeFixture {
        setup_forge_fixture(true)
    }

    fn setup_forge_fixture(with_origin: bool) -> PrModeFixture {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let ws =
            Arc::new(Workspace::open(WorkspaceConfig::new(dir.path().join("worktrees"))).unwrap());
        let git = ws.git();
        git.cmd(&repo)
            .args(["init", "-q", "-b", "main"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "user.name", "Test"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "user.email", "test@example.invalid"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "commit.gpgsign", "false"])
            .run()
            .unwrap();
        if with_origin {
            git.cmd(&repo)
                .args(["remote", "add", "origin", "https://github.com/acme/app.git"])
                .run()
                .unwrap();
        }
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        git.cmd(&repo).args(["add", "-A"]).run().unwrap();
        git.cmd(&repo)
            .args(["commit", "-q", "--no-verify", "-m", "base"])
            .run()
            .unwrap();
        let base_oid = git.head(&repo).unwrap().unwrap();

        let rec = ws
            .create(&CreateRequest {
                repo_path: repo.clone(),
                workflow_id: "wf-pr-1".into(),
                base_ref: "refs/heads/main".into(),
                mode: CheckoutMode::default(),
                start_from_origin: false,
            })
            .unwrap();
        let wt = ws.active_path(&rec.worktree_id).unwrap();
        let branch = rec.branch.clone().unwrap();
        let short_branch = branch.trim_start_matches("refs/heads/").to_owned();
        std::fs::write(wt.join("change.txt"), "feature\n").unwrap();
        git.cmd(&wt).args(["add", "-A"]).run().unwrap();
        git.cmd(&wt)
            .args(["commit", "-q", "--no-verify", "-m", "feature"])
            .run()
            .unwrap();
        let head_oid = git.head(&wt).unwrap().unwrap();

        let fake = Arc::new(FakeProviders::new());
        fake.add_token("tok-gh-1", "101", "alice");
        fake.gh_set_branch("acme/app", "main", &base_oid);
        fake.gh_set_branch("acme/app", &short_branch, &head_oid);

        let pr_reads_fail_after_merge = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut cfg = ConnectorsConfig::new(dir.path().join("connectors"));
        cfg.transport = Arc::new(ForgeTransport {
            fake: fake.clone(),
            advertised_base: base_oid.clone(),
            pr_reads_fail_after_merge: pr_reads_fail_after_merge.clone(),
            merged: std::sync::atomic::AtomicBool::new(false),
        });
        cfg.vault = Some(Arc::new(MemoryVault::new()));
        cfg.governance = Arc::new(AllowAll);
        let svc = Arc::new(Connectors::open(cfg, tamma_connectors::null_sink()).unwrap());
        svc.recover().unwrap();
        svc.call(
            "connector.account.bind",
            "test",
            json!({
                "account_id": "gh-1",
                "kind": "github",
                "host": "github.com",
                "credential": {"secret": "tok-gh-1"},
                "scopes": ["repo"],
                "bindings": [{
                    "project_id": "proj-1",
                    "purpose": "forge",
                }],
            }),
        )
        .unwrap();
        svc.call(
            "connector.project_repo.confirm",
            "test",
            json!({
                "project_id": "proj-1",
                "host": "github.com",
                "repo": "acme/app",
            }),
        )
        .unwrap();

        let cell = Arc::new(OnceLock::new());
        let _ = cell.set(Arc::downgrade(&svc));
        let forge = WorkflowForge {
            workspace: ws.clone(),
            connectors: cell,
        };
        PrModeFixture {
            _dir: dir,
            repo,
            ws,
            _svc: svc,
            fake,
            forge,
            wt_id: rec.worktree_id,
            branch,
            base_oid,
            head_oid,
            pr_reads_fail_after_merge,
        }
    }

    fn stale_edit(edit: StaleEdit, key: &str, repo: &std::path::Path) -> StaleEditRequest {
        StaleEditRequest {
            effect_key: key.into(),
            project_id: "proj-1".into(),
            workflow_id: "wf-status".into(),
            repo_path: Some(repo.to_path_buf()),
            edit,
        }
    }

    /// A pull request the fixture's connector opened itself, with a description and labels.
    fn own_pr(fx: &PrModeFixture) -> u64 {
        let short = fx.branch.trim_start_matches("refs/heads/");
        let pr = fx
            ._svc
            .call(
                "forge.pr.create",
                "test",
                json!({"account_id": "gh-1", "project_id": "proj-1", "repo": "acme/app", "head": short, "base": "main",
                       "title": "Fix", "command_id": "create-own", "confirmed": true}),
            )
            .unwrap();
        let number = pr["pr"]["number"].as_u64().unwrap();
        fx.fake.gh_set_pr_text(
            "acme/app",
            number,
            "Summary\n- [ ] D15-26: pending\n",
            &["status: in progress"],
        );
        for l in ["status: in progress", "status: done"] {
            fx.fake.gh_add_repo_label("acme/app", l);
        }
        number
    }

    fn body_edit(repo: &str, number: u64) -> StaleEdit {
        StaleEdit::PrBody {
            repo: repo.into(),
            number,
            from: "- [ ] D15-26: pending".into(),
            to: "- [x] D15-26: done".into(),
        }
    }

    /// Status-answer's fix-stale edits go through the project's GitHub connector, change only
    /// the named line or label, and change nothing a second time.
    #[test]
    fn stale_edits_change_the_pull_request_once_and_only_in_the_projects_repo() {
        let fx = setup_pr_mode();
        let number = own_pr(&fx);
        let req = |edit, key: &str| stale_edit(edit, key, &fx.repo);
        assert!(fx
            .forge
            .pr_opened_by_tamma(&req(body_edit("acme/app", number), "k"))
            .unwrap());
        let first = fx
            .forge
            .edit_stale(&req(body_edit("acme/app", number), "wf-status:fix-stale:a"))
            .unwrap();
        assert_eq!(first["changed"], true);
        let again = fx
            .forge
            .edit_stale(&req(body_edit("acme/app", number), "wf-status:fix-stale:b"))
            .unwrap();
        assert_eq!(again["changed"], false);
        let label = StaleEdit::PrLabel {
            repo: "acme/app".into(),
            number,
            remove: "status: in progress".into(),
            add: Some("status: done".into()),
        };
        let out = fx
            .forge
            .edit_stale(&req(label, "wf-status:fix-stale:c"))
            .unwrap();
        assert_eq!(out["changed"], true);
        let pr = fx.fake.gh_pr("acme/app", number).unwrap();
        assert_eq!(pr.body, "Summary\n- [x] D15-26: done\n");
        assert_eq!(pr.labels, ["status: done"]);

        // Another repository is never edited, even with the same account.
        fx.fake
            .gh_set_pr_text("acme/other", 7, "- [ ] D15-26: pending", &[]);
        assert!(fx
            .forge
            .edit_stale(&req(body_edit("acme/other", 7), "wf-status:fix-stale:d"))
            .is_err());
        assert_eq!(
            fx.fake.gh_pr("acme/other", 7).unwrap().body,
            "- [ ] D15-26: pending"
        );
    }

    #[test]
    fn another_authors_pull_request_description_is_never_edited() {
        let fx = setup_pr_mode();
        own_pr(&fx);
        // Number 40 in the same repository: opened by someone else.
        fx.fake
            .gh_set_pr_text("acme/app", 40, "- [ ] D15-26: pending\n", &[]);
        let req = stale_edit(body_edit("acme/app", 40), "wf-status:fix-stale:x", &fx.repo);
        assert!(!fx.forge.pr_opened_by_tamma(&req).unwrap());
        let e = fx.forge.edit_stale(&req).unwrap_err();
        assert_eq!(e.reason.as_deref(), Some("FORGE.NOT_OWN_PR"));
        assert_eq!(
            fx.fake.gh_pr("acme/app", 40).unwrap().body,
            "- [ ] D15-26: pending\n"
        );
    }

    fn outside_commit(dir: &std::path::Path, msg: &str) {
        let ok = tamma_core::process::Cmd::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--no-verify",
                "-qm",
                msg,
            ])
            .status()
            .unwrap()
            .success();
        assert!(ok, "commit {msg}");
    }

    #[test]
    fn a_push_blocked_against_the_advertised_base_keeps_the_run_branch() {
        let fx = setup_pr_mode();
        let git = fx.ws.git();
        let wt = fx.ws.active_path(&fx.wt_id).unwrap();
        let checkpoint = fx.ws.checkpoint_begin(&fx.wt_id, "run", "turn").unwrap();
        let snap = fx
            .ws
            .checkpoint_end(&checkpoint.checkpoint_id)
            .unwrap()
            .after
            .unwrap();
        let secret = fx.repo.join(".env");
        std::fs::write(&secret, "test fixture").unwrap();
        git.cmd(&fx.repo).args(["add", ".env"]).run().unwrap();
        // Plain git, as a person might commit outside Tamma: Tamma's own commits refuse it.
        outside_commit(&fx.repo, "fixture addition");
        git.cmd(&fx.repo).args(["rm", ".env"]).run().unwrap();
        git.cmd(&fx.repo)
            .args(["commit", "-qm", "fixture removal"])
            .run()
            .unwrap();
        let main = git.head(&fx.repo).unwrap().unwrap();
        let candidate = git
            .cmd(&wt)
            .args(["commit-tree", &snap.tree, "-p", &main, "-m", "reviewed"])
            .run()
            .unwrap()
            .text();

        let err = fx
            .forge
            .perform(&EffectRequest {
                repo_path: Some(fx.repo.clone()),
                project_id: "proj-1".into(),
                base_branch: Some("refs/heads/main".into()),
                worktree_id: Some(fx.wt_id.clone()),
                effect_key: "wf-pr-1:push:g1".into(),
                action_key: "effect:git.push".into(),
                workflow_id: "wf-pr-1".into(),
                branch: Some(fx.branch.clone()),
                head: Some(candidate),
                title: "Ship feature".into(),
                previous: None,
                merge_allowed: false,
            })
            .unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("REPO.BLOCKED_SECRET"));
        let data = err.data.unwrap();
        assert_eq!(data["step_id"], "push");
        assert!(!data.to_string().contains(".env"));
        assert_eq!(
            git.head(&wt).unwrap().as_deref(),
            Some(fx.head_oid.as_str())
        );
    }

    #[test]
    fn a_blocked_local_merge_keeps_the_run_branch_and_index() {
        let fx = setup_forge_fixture(false);
        let git = fx.ws.git();
        let wt = fx.ws.active_path(&fx.wt_id).unwrap();
        std::fs::write(wt.join(".env"), "test fixture").unwrap();
        git.cmd(&wt).args(["add", ".env"]).run().unwrap();
        // Plain git, as a person might commit outside Tamma: Tamma's own commits refuse it.
        outside_commit(&wt, "fixture addition");
        git.cmd(&wt).args(["rm", ".env"]).run().unwrap();
        std::fs::write(wt.join("reviewed.txt"), "reviewed change").unwrap();
        git.cmd(&wt).args(["add", "reviewed.txt"]).run().unwrap();
        git.cmd(&wt)
            .args(["commit", "-qm", "fixture removal and change"])
            .run()
            .unwrap();
        let candidate = git.head(&wt).unwrap().unwrap();
        git.cmd(&wt)
            .args(["reset", "--mixed", &fx.head_oid])
            .run()
            .unwrap();
        let cp = fx.ws.checkpoint_begin(&fx.wt_id, "run", "turn").unwrap();
        let sealed = fx.ws.checkpoint_end(&cp.checkpoint_id).unwrap();
        let index = sealed.after.unwrap().index_tree.unwrap();
        let err = fx
            .forge
            .perform(&EffectRequest {
                repo_path: Some(fx.repo.clone()),
                project_id: "proj-1".into(),
                base_branch: Some("refs/heads/main".into()),
                worktree_id: Some(fx.wt_id.clone()),
                effect_key: "wf-pr-1:merge:g1".into(),
                action_key: "effect:forge.pr.merge".into(),
                workflow_id: "wf-pr-1".into(),
                branch: Some(fx.branch.clone()),
                head: Some(candidate),
                title: "Ship feature".into(),
                previous: Some(json!({"mode": "local"})),
                merge_allowed: false,
            })
            .unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("REPO.BLOCKED_SECRET"));
        assert_eq!(
            git.head(&wt).unwrap().as_deref(),
            Some(fx.head_oid.as_str())
        );
        assert_eq!(git.cmd(&wt).arg("write-tree").run().unwrap().text(), index);
        assert_eq!(
            git.head(&fx.repo).unwrap().as_deref(),
            Some(fx.base_oid.as_str())
        );
    }

    /// An agent may check out any commit in its own worktree (`git.switch.ref`). Work it
    /// commits on a detached `HEAD` is on no branch, so the merge step refuses to merge until
    /// the worktree is back on the run's branch: nothing off the branch is merged or dropped.
    #[test]
    fn a_merge_refuses_a_worktree_left_off_its_branch() {
        let fx = setup_forge_fixture(false);
        let git = fx.ws.git();
        let wt = fx.ws.active_path(&fx.wt_id).unwrap();
        git.cmd(&wt)
            .args(["checkout", "-q", "--detach", &fx.base_oid])
            .run()
            .unwrap();
        std::fs::write(wt.join("detached.txt"), "work on no branch\n").unwrap();
        git.cmd(&wt).args(["add", "-A"]).run().unwrap();
        git.cmd(&wt)
            .args(["commit", "-q", "--no-verify", "-m", "detached work"])
            .run()
            .unwrap();
        let detached = git.head(&wt).unwrap().unwrap();
        for head in [detached, fx.head_oid.clone()] {
            let result = fx.forge.perform(&EffectRequest {
                repo_path: Some(fx.repo.clone()),
                project_id: "proj-1".into(),
                base_branch: Some("refs/heads/main".into()),
                worktree_id: Some(fx.wt_id.clone()),
                effect_key: "wf-pr-1:merge:g1".into(),
                action_key: "effect:forge.pr.merge".into(),
                workflow_id: "wf-pr-1".into(),
                branch: Some(fx.branch.clone()),
                head: Some(head.clone()),
                title: "Ship feature".into(),
                previous: Some(json!({"mode": "local"})),
                merge_allowed: true,
            });
            let err = result.expect_err(&head).to_string();
            assert!(err.contains("detached HEAD"), "{head}: {err}");
            let main = git.resolve_commit(&fx.repo, "refs/heads/main").unwrap().oid;
            assert_eq!(main, fx.base_oid);
            let run_branch = git.resolve_commit(&fx.repo, &fx.branch).unwrap().oid;
            assert_eq!(run_branch, fx.head_oid);
        }
    }

    #[test]
    fn remote_repo_never_local_merges_even_when_merge_allowed_and_leaves_files_untouched() {
        let PrModeFixture {
            _dir,
            repo,
            ws,
            forge,
            wt_id,
            branch,
            base_oid,
            head_oid,
            ..
        } = setup_pr_mode();
        let git = ws.git();
        let before_readme = std::fs::read(repo.join("README.md")).unwrap();
        // Repo STILL has `origin` remote: both `effect:forge.pr.merge` (with no PR) and
        // `effect:git.merge.base` must refuse to touch `main` or the person's files, even with
        // `merge_allowed: true`, keeping the work on Tamma's run branch.
        for action_key in ["effect:forge.pr.merge", "effect:git.merge.base"] {
            let out = forge
                .perform(&EffectRequest {
                    repo_path: Some(repo.clone()),
                    project_id: "proj-1".into(),
                    base_branch: Some("refs/heads/main".into()),
                    worktree_id: Some(wt_id.clone()),
                    effect_key: format!("wf-pr-1:{action_key}:g1"),
                    action_key: action_key.into(),
                    workflow_id: "wf-pr-1".into(),
                    branch: Some(branch.clone()),
                    head: Some(head_oid.clone()),
                    title: "Ship feature".into(),
                    previous: None,
                    merge_allowed: true,
                })
                .unwrap();
            assert_eq!(out["merged"], false, "{action_key}: {out}");
            assert_eq!(out["mode"], "remote_present", "{action_key}: {out}");
            assert_eq!(out["remote_present"], true, "{action_key}: {out}");
            assert_eq!(
                git.resolve_commit(&repo, "refs/heads/main").unwrap().oid,
                base_oid,
                "main ref must be byte-for-byte unchanged"
            );
            assert_eq!(
                std::fs::read(repo.join("README.md")).unwrap(),
                before_readme,
                "person's files must be byte-for-byte unchanged"
            );
            assert!(!repo.join("change.txt").exists());
            assert_eq!(
                git.resolve_commit(&repo, &branch).unwrap().oid,
                head_oid,
                "work must remain safely on Tamma's branch"
            );
        }
    }

    #[test]
    fn local_merge_never_writes_in_the_checkout() {
        let PrModeFixture {
            _dir,
            repo,
            ws,
            forge,
            wt_id,
            branch,
            base_oid,
            head_oid,
            ..
        } = setup_forge_fixture(false);
        let git = ws.git();
        let short = branch.trim_start_matches("refs/heads/").to_owned();
        let merge = || {
            forge.perform(&EffectRequest {
                repo_path: Some(repo.clone()),
                project_id: "proj-1".into(),
                base_branch: Some("refs/heads/main".into()),
                worktree_id: Some(wt_id.clone()),
                effect_key: "wf-pr-1:merge:g1".into(),
                action_key: "effect:git.merge.base".into(),
                workflow_id: "wf-pr-1".into(),
                branch: Some(branch.clone()),
                head: Some(head_oid.clone()),
                title: "Ship feature".into(),
                previous: Some(json!({"mode": "local"})),
                merge_allowed: false,
            })
        };
        std::fs::write(repo.join("README.md"), "unsaved\n").unwrap();
        let untouched = |head: &str| {
            assert_eq!(git.head(&repo).unwrap().as_deref(), Some(head));
            assert_eq!(
                std::fs::read_to_string(repo.join("README.md")).unwrap(),
                "unsaved\n"
            );
            assert!(!repo.join("change.txt").exists());
        };

        // `main` is checked out in the person's checkout: the work waits on its branch.
        let out = merge().unwrap();
        assert_eq!(out["merged"], false, "{out}");
        assert_eq!(out["ready_to_merge"], true);
        assert_eq!(
            out["message"],
            format!(
                "Your work is on branch {short}. Merge it into main when ready: git merge {short}"
            )
        );
        untouched(&base_oid);

        // Once nothing has `main` checked out, only its ref fast-forwards.
        git.cmd(&repo)
            .args(["checkout", "-q", "-b", "side"])
            .run()
            .unwrap();
        let out = merge().unwrap();
        assert_eq!(out["merged"], true, "{out}");
        let main = git.resolve_commit(&repo, "refs/heads/main").unwrap().oid;
        assert_eq!(main, head_oid);
        untouched(&base_oid);
    }

    #[test]
    fn an_allowed_local_merge_fast_forwards_a_clean_root() {
        let PrModeFixture {
            _dir,
            repo,
            ws,
            forge,
            wt_id,
            branch,
            base_oid,
            head_oid,
            ..
        } = setup_forge_fixture(false);
        let git = ws.git();
        let short = branch.trim_start_matches("refs/heads/").to_owned();
        let merge = |merge_allowed: bool| {
            forge.perform(&EffectRequest {
                repo_path: Some(repo.clone()),
                project_id: "proj-1".into(),
                base_branch: Some("refs/heads/main".into()),
                worktree_id: Some(wt_id.clone()),
                effect_key: "wf-pr-1:merge:g1".into(),
                action_key: "effect:git.merge.base".into(),
                workflow_id: "wf-pr-1".into(),
                branch: Some(branch.clone()),
                head: Some(head_oid.clone()),
                title: "Ship feature".into(),
                previous: Some(json!({"mode": "local"})),
                merge_allowed,
            })
        };

        // Without an allowed merge, a clean root still waits, as in #199.
        let out = merge(false).unwrap();
        assert_eq!(out["ready_to_merge"], true, "{out}");
        assert!(out.get("root_fast_forward").is_none(), "{out}");
        assert_eq!(git.head(&repo).unwrap().as_deref(), Some(base_oid.as_str()));

        // Allowed, but a tracked file has changes: waits, and says why without naming files.
        std::fs::write(repo.join("README.md"), "unsaved\n").unwrap();
        let out = merge(true).unwrap();
        assert_eq!(out["merged"], false, "{out}");
        assert_eq!(out["ready_to_merge"], true);
        assert_eq!(out["root_fast_forward"]["fast_forwarded"], false);
        assert_eq!(
            out["root_fast_forward"]["blocked_by"],
            "uncommitted_changes"
        );
        assert_eq!(
            out["message"],
            format!(
                "Your work is on branch {short}. Merge it into main when ready: git merge {short} \
                 (Not merged automatically: the project folder has uncommitted changes.)"
            )
        );
        assert!(!out.to_string().contains("README"), "{out}");
        assert_eq!(git.head(&repo).unwrap().as_deref(), Some(base_oid.as_str()));
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            "unsaved\n"
        );

        std::fs::write(repo.join("README.md"), "base\n").unwrap();

        // Only a nested repository has changes. The output is stored with the run, which events, the
        // Orchestrator's prompt and MCP clients read: it says so and never which one.
        let nested = repo.join("private-lib");
        std::fs::create_dir(&nested).unwrap();
        let in_nested = |args: &[&str]| {
            let c = git.cmd(&nested).checkpoint_identity();
            c.args(args).run().unwrap()
        };
        in_nested(&["init", "-q"]);
        std::fs::write(nested.join("f"), "f\n").unwrap();
        in_nested(&["add", "-A"]);
        in_nested(&["commit", "-q", "--no-verify", "-m", "n"]);
        let before = git.head(&repo).unwrap().unwrap();
        git.cmd(&repo).args(["add", "private-lib"]).run().unwrap();
        git.cmd(&repo)
            .args(["commit", "-q", "--no-verify", "-m", "track it"])
            .run()
            .unwrap();
        std::fs::write(nested.join("f"), "edited\n").unwrap();
        let out = merge(true).unwrap();
        assert_eq!(
            out["root_fast_forward"]["blocked_by"],
            "uncommitted_changes"
        );
        assert!(
            out["message"]
                .as_str()
                .unwrap()
                .contains("a repository nested in the project folder"),
            "{out}"
        );
        assert!(!out.to_string().contains("private-lib"), "{out}");
        git.cmd(&repo)
            .args(["reset", "-q", "--hard", &before])
            .run()
            .unwrap();
        std::fs::remove_dir_all(&nested).unwrap();

        // Allowed and clean: the root fast-forwards and the work has landed.
        let out = merge(true).unwrap();
        assert_eq!(out["merged"], true, "{out}");
        assert!(out.get("ready_to_merge").is_none(), "{out}");
        assert_eq!(out["root_fast_forward"], json!({"fast_forwarded": true}));
        assert_eq!(git.head(&repo).unwrap().as_deref(), Some(head_oid.as_str()));
        // Checked out by Git, so `core.autocrlf` may have turned the line ending into CRLF.
        assert_eq!(
            std::fs::read_to_string(repo.join("change.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "feature\n"
        );
    }

    #[test]
    fn pr_mode_merge_uses_forge_api_not_local_git_merge_and_reconciles() {
        let PrModeFixture {
            _dir,
            repo,
            ws,
            _svc,
            fake,
            forge,
            wt_id,
            branch,
            base_oid,
            head_oid,
            ..
        } = setup_pr_mode();

        // Step 1: PR create via WorkflowForge.
        let pr_req = EffectRequest {
            repo_path: Some(repo.clone()),
            project_id: "proj-1".into(),
            base_branch: Some("refs/heads/main".into()),
            worktree_id: Some(wt_id.clone()),
            effect_key: "wf-pr-1:pr:g1".into(),
            action_key: "effect:forge.pr.create".into(),
            workflow_id: "wf-pr-1".into(),
            branch: Some(branch.clone()),
            head: Some(head_oid.clone()),
            title: "Ship feature".into(),
            previous: Some(json!({
                "mode": "github",
                "repo": "acme/app",
                "account_id": "gh-1",
                "pushed": branch,
                "head": head_oid,
            })),
            merge_allowed: false,
        };
        let pr_out = forge.perform(&pr_req).unwrap();
        let pr_number = pr_out["pr"]["number"].as_u64().unwrap();
        let recovered = forge.reconcile(&pr_req.effect_key).unwrap();
        assert_eq!(recovered["base"], "main");
        assert_eq!(recovered["worktree_id"], wt_id);
        assert_eq!(recovered["head"], head_oid);

        // Step 2: Merge in PR mode — must call forge API, NOT local `git merge --ff-only`.
        let merge_req = EffectRequest {
            repo_path: Some(repo.clone()),
            project_id: "proj-1".into(),
            base_branch: Some("refs/heads/main".into()),
            worktree_id: Some(wt_id.clone()),
            effect_key: "wf-pr-1:merge:g1".into(),
            action_key: "effect:forge.pr.merge".into(),
            workflow_id: "wf-pr-1".into(),
            branch: Some(branch),
            head: Some(head_oid.clone()),
            title: "Ship feature".into(),
            previous: Some(pr_out),
            merge_allowed: false,
        };
        let merge_out = forge.perform(&merge_req).unwrap();
        assert_eq!(
            merge_out["mode"], "github",
            "PR mode merge must stay in github mode: {merge_out}"
        );
        assert_eq!(merge_out["merged"], true);
        assert!(
            fake.gh_pr("acme/app", pr_number).unwrap().merged,
            "PR must be merged via the GitHub forge API"
        );
        // Local `main` must NOT have been fast-forward merged locally.
        assert_eq!(
            ws.git().head(&repo).unwrap().as_deref(),
            Some(base_oid.as_str()),
            "PR mode must not run local git merge --ff-only on the working checkout"
        );

        // Step 3: Reconcile must return the settled merge result for the effect key.
        let reconciled = forge.reconcile("wf-pr-1:merge:g1");
        assert!(
            reconciled.is_some(),
            "WorkflowForge::reconcile must reconcile a settled/dispatched forge effect"
        );
        assert_eq!(reconciled.unwrap()["merged"], true);
    }

    #[test]
    fn reconcile_recovers_uncertain_pr_merge_from_forge_without_double_merge() {
        let PrModeFixture {
            _dir,
            repo,
            ws,
            _svc,
            fake,
            forge,
            wt_id,
            branch,
            head_oid,
            ..
        } = setup_pr_mode();

        let pr_out = forge
            .perform(&EffectRequest {
                repo_path: Some(repo.clone()),
                project_id: "proj-1".into(),
                base_branch: Some("refs/heads/main".into()),
                worktree_id: Some(wt_id.clone()),
                effect_key: "wf-pr-1:pr:g1".into(),
                action_key: "effect:forge.pr.create".into(),
                workflow_id: "wf-pr-1".into(),
                branch: Some(branch.clone()),
                head: Some(head_oid.clone()),
                title: "Ship feature".into(),
                previous: Some(json!({
                    "mode": "github",
                    "repo": "acme/app",
                    "account_id": "gh-1",
                    "pushed": branch,
                    "head": head_oid,
                })),
                merge_allowed: false,
            })
            .unwrap();
        let pr_number = pr_out["pr"]["number"].as_u64().unwrap();

        // Simulate a lost HTTP response after GitHub applied the merge.
        fake.lose_after_apply("/merge");
        let err = forge
            .perform(&EffectRequest {
                repo_path: Some(repo.clone()),
                project_id: "proj-1".into(),
                base_branch: Some("refs/heads/main".into()),
                worktree_id: Some(wt_id.clone()),
                effect_key: "wf-pr-1:merge:g1".into(),
                action_key: "effect:forge.pr.merge".into(),
                workflow_id: "wf-pr-1".into(),
                branch: Some(branch),
                head: Some(head_oid.clone()),
                title: "Ship feature".into(),
                previous: Some(pr_out),
                merge_allowed: false,
            })
            .unwrap_err();
        assert!(
            err.outcome_unknown,
            "lost merge response must surface outcome_unknown=true: {err:?}"
        );

        let reconciled = forge
            .reconcile("wf-pr-1:merge:g1")
            .expect("reconcile must fetch the merged PR state from the forge");
        assert_eq!(reconciled["mode"], "github");
        assert_eq!(reconciled["merged"], true);
        assert_eq!(reconciled["reconciled"], true);
        assert_eq!(reconciled["worktree_id"], wt_id);
        assert_eq!(reconciled["base"], "main");
        assert_eq!(reconciled["head"], head_oid);
        assert!(
            reconciled["worktree_path"]
                .as_str()
                .is_some_and(|p| !p.is_empty()),
            "reconciled PR merge must include worktree_path: {reconciled}"
        );
        assert_eq!(fake.gh_pr("acme/app", pr_number).unwrap().merge_attempts, 1);

        // Verify the reconciled fields allow finish_effect's cleanup to delete the worktree & branch.
        ws.remove_remotely_merged(
            reconciled["worktree_id"].as_str().unwrap(),
            reconciled["head"].as_str().unwrap(),
        )
        .expect("reconciled PR merge must allow remote-merge worktree cleanup");
        assert!(ws.list(None).unwrap().is_empty());
        assert!(ws
            .git()
            .cmd(&repo)
            .args(["branch", "--list", "tamma/*"])
            .run()
            .unwrap()
            .text()
            .is_empty());
    }

    #[test]
    fn pr_create_rejects_mismatched_remote_head_sha() {
        let PrModeFixture {
            _dir,
            repo,
            _svc,
            fake,
            forge,
            wt_id,
            branch,
            head_oid,
            ..
        } = setup_pr_mode();

        // Simulate another writer advancing the remote branch to a different commit B before
        // `effect:forge.pr.create` runs for reviewed commit A (`head_oid`).
        let other_commit = "b".repeat(40);
        fake.gh_set_branch(
            "acme/app",
            branch.trim_start_matches("refs/heads/"),
            &other_commit,
        );

        let pr_req = EffectRequest {
            repo_path: Some(repo),
            project_id: "proj-1".into(),
            base_branch: Some("refs/heads/main".into()),
            worktree_id: Some(wt_id),
            effect_key: "wf-pr-1:pr-mismatch:g1".into(),
            action_key: "effect:forge.pr.create".into(),
            workflow_id: "wf-pr-1".into(),
            branch: Some(branch.clone()),
            head: Some(head_oid.clone()),
            title: "Ship feature".into(),
            previous: Some(json!({
                "mode": "github",
                "repo": "acme/app",
                "account_id": "gh-1",
                "pushed": branch,
                "head": head_oid,
            })),
            merge_allowed: false,
        };
        let err = forge
            .perform(&pr_req)
            .expect_err("PR with head_sha != reviewed head must not report delivery success");
        assert!(
            err.message.contains(&other_commit) && err.message.contains(&head_oid),
            "error must name both remote PR head and reviewed commit: {err:?}"
        );
    }
}
