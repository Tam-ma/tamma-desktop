//! Branch stacks over system Git (D8-2).
//!
//! A stack is an ordered set of local branches where every leg names a parent (the trunk or
//! an earlier leg). Parents may be unpublished local branches: tips are resolved from
//! `refs/heads/*` and never require a remote. The graph is validated root-first (no cycles,
//! no duplicate branches, no unknown parents) and each leg records its observed tip and the
//! parent tip it was built on (`base_oid`), which is what restack planning and drift
//! detection compare against.
//!
//! Restack executes `git rebase --onto <new parent tip> <old base>` in a private detached
//! worktree, then moves the branch with a compare-and-set `update-ref <new> <expected old>`:
//! the user's checkout is never touched, a conflict aborts cleanly, and a branch that moved
//! externally in the meantime is refused instead of overwritten.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tamma_git::Git;

use crate::error::{codes, ConnectorError, Result};

/// One requested leg.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegSpec {
    pub branch: String,
    /// Parent branch (trunk or an earlier leg); defaults to the previous leg, or the trunk for
    /// the first leg.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// Validates a short local branch name (no `refs/` prefix, no revision syntax).
pub fn validate_branch(name: &str) -> Result<()> {
    tamma_git::runner::validate_user_ref(name)
        .map_err(|e| ConnectorError::invalid(e.to_string()))?;
    if name.starts_with("refs/") || name == "HEAD" || name.len() > 200 {
        return Err(ConnectorError::invalid(format!(
            "`{name}` must be a short local branch name"
        )));
    }
    Ok(())
}

/// Orders legs root-first and resolves default parents. Rejects cycles, duplicates, self
/// parents and parents that are neither the trunk nor a leg.
pub fn order_legs(trunk: &str, specs: &[LegSpec]) -> Result<Vec<(String, String)>> {
    if specs.is_empty() || specs.len() > 64 {
        return Err(ConnectorError::coded(
            tamma_core::ErrorCode::InvalidParams,
            codes::STACK_INVALID,
            "a stack needs 1-64 legs",
        ));
    }
    validate_branch(trunk)?;
    let mut resolved: Vec<(String, String)> = Vec::with_capacity(specs.len());
    for (i, s) in specs.iter().enumerate() {
        validate_branch(&s.branch)?;
        if s.branch == trunk {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::InvalidParams,
                codes::STACK_INVALID,
                "the trunk cannot be a stack leg",
            ));
        }
        if resolved.iter().any(|(b, _)| *b == s.branch) {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::InvalidParams,
                codes::STACK_INVALID,
                format!("branch `{}` appears twice", s.branch),
            ));
        }
        let parent = match &s.parent {
            Some(p) => p.clone(),
            None if i == 0 => trunk.to_owned(),
            None => specs[i - 1].branch.clone(),
        };
        if parent == s.branch {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::InvalidParams,
                codes::STACK_CYCLE,
                format!("`{}` cannot be its own parent", s.branch),
            ));
        }
        resolved.push((s.branch.clone(), parent));
    }
    for (_, p) in &resolved {
        if p != trunk && !resolved.iter().any(|(b, _)| b == p) {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::InvalidParams,
                codes::STACK_INVALID,
                format!("parent `{p}` is neither the trunk nor a leg"),
            ));
        }
    }
    // Kahn-style root-first ordering; anything left over is a cycle.
    let mut ordered: Vec<(String, String)> = Vec::new();
    let mut placed: Vec<String> = vec![trunk.to_owned()];
    while ordered.len() < resolved.len() {
        let next = resolved
            .iter()
            .find(|(b, p)| !placed.contains(b) && placed.contains(p))
            .cloned();
        match next {
            Some((b, p)) => {
                placed.push(b.clone());
                ordered.push((b, p));
            }
            None => {
                return Err(ConnectorError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    codes::STACK_CYCLE,
                    "the stack's parent edges form a cycle",
                ))
            }
        }
    }
    Ok(ordered)
}

/// The full OID of a local branch tip.
pub fn tip(git: &Git, repo: &Path, branch: &str) -> Result<String> {
    validate_branch(branch)?;
    Ok(git
        .resolve_commit(repo, &format!("refs/heads/{branch}"))?
        .oid)
}

/// `true` when `ancestor` is reachable from `descendant`.
pub fn contains(git: &Git, repo: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    Ok(git.is_ancestor(repo, ancestor, descendant)?)
}

/// Outcome of one leg restack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restacked {
    pub branch: String,
    pub old_tip: String,
    pub new_tip: String,
    pub new_base: String,
}

/// Rebases `branch` (currently `expected_tip`, built on `old_base`) onto `new_base` in a
/// private detached worktree and moves the branch with a CAS.
pub fn restack_leg(
    git: &Git,
    repo: &Path,
    scratch: &Path,
    branch: &str,
    expected_tip: &str,
    old_base: &str,
    new_base: &str,
) -> Result<Restacked> {
    validate_branch(branch)?;
    let git = git.with_defaults(tamma_git::repo_guard::SAFE_OPTIONS);
    if tamma_git::repo_guard::own_checkout_drivers(&git, repo)? {
        return Err(ConnectorError::invalid(
            "repository settings name a checkout filter or merge driver",
        ));
    }
    use tamma_git::hygiene::{guard, range_changes, Guarded};
    for (from, to) in [(old_base, expected_tip), (expected_tip, new_base)] {
        guard(&range_changes(&git, repo, Some(from), to)?, Guarded::Commit)?;
    }
    std::fs::create_dir_all(scratch)?;
    let tmp: PathBuf = scratch.join(format!("restack-{}", uuid::Uuid::new_v4().simple()));
    // No hook runs (the checkout's `post-checkout`, `pre-rebase`, `post-rewrite`, … are the
    // project's programs, and anything in a checkout could have changed them), and only the
    // usual transports. `core.hooksPath` names a path below a file, so nothing can be there.
    let no_hooks = scratch.join(".no-hooks");
    if !std::fs::symlink_metadata(&no_hooks).is_ok_and(|m| m.is_file()) {
        let _ = std::fs::remove_dir_all(&no_hooks);
        std::fs::write(&no_hooks, b"")?;
    }
    let mut hooks_off = std::ffi::OsString::from("core.hooksPath=");
    hooks_off.push(no_hooks.join("none").as_os_str());
    let git = &git.with_defaults([std::ffi::OsString::from("-c"), hooks_off]);
    git.cmd(repo)
        .args(["worktree", "add", "--detach", "--end-of-options"])
        .arg(&tmp)
        .arg(expected_tip)
        .run()?;
    let cleanup = |git: &Git| {
        let _ = git
            .cmd(repo)
            .args(["worktree", "remove", "--force", "--end-of-options"])
            .arg(&tmp)
            .run_allow_fail();
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = git.cmd(repo).args(["worktree", "prune"]).run_allow_fail();
    };
    // Rewriting commits needs a committer identity (repo-local or user config is inherited);
    // fail clearly instead of mislabeling git's refusal as a conflict.
    match git.has_identity(&tmp) {
        Ok(true) => {}
        Ok(false) => {
            cleanup(git);
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::InvalidRequest,
                codes::GIT_IDENTITY,
                "git has no committer identity for this repository; set user.name and user.email",
            )
            .with_detail(serde_json::json!({"branch": branch})));
        }
        Err(e) => {
            cleanup(git);
            return Err(e.into());
        }
    }
    let rebase = git
        .cmd(&tmp)
        .args([
            "rebase",
            "--no-autostash",
            "--no-verify",
            "--no-gpg-sign",
            "--onto",
            new_base,
            old_base,
        ])
        .run_allow_fail();
    let rebase = match rebase {
        Ok(out) => out,
        Err(e) => {
            cleanup(git);
            return Err(e.into());
        }
    };
    if !rebase.success() {
        // Only unmerged paths are a conflict; anything else is a git failure surfaced as is.
        let unmerged = git
            .cmd(&tmp)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .run_allow_fail()
            .map(|o| o.text())
            .unwrap_or_default();
        let _ = git.cmd(&tmp).args(["rebase", "--abort"]).run_allow_fail();
        cleanup(git);
        if !unmerged.is_empty() || rebase.stderr.contains("CONFLICT") {
            let files: Vec<&str> = unmerged.lines().take(50).collect();
            return Err(ConnectorError::conflict(
                codes::RESTACK_CONFLICT,
                format!("restacking `{branch}` onto its parent conflicts; resolve it manually"),
            )
            .with_detail(serde_json::json!({"branch": branch, "conflicted_paths": files})));
        }
        return Err(git_failure(branch, "rebase", &rebase.stderr));
    }
    let new_tip = match git.head(&tmp) {
        Ok(Some(h)) => h,
        Ok(None) => {
            cleanup(git);
            return Err(ConnectorError::internal("restack produced no commit"));
        }
        Err(e) => {
            cleanup(git);
            return Err(e.into());
        }
    };
    if let Err(err) = range_changes(git, &tmp, Some(new_base), &new_tip)
        .and_then(|set| guard(&set, Guarded::Commit))
    {
        cleanup(git);
        return Err(err.into());
    }
    let moved = git
        .cmd(repo)
        .args(["update-ref", "-m", "tamma: restack", "--end-of-options"])
        .arg(format!("refs/heads/{branch}"))
        .arg(&new_tip)
        .arg(expected_tip)
        .run_allow_fail();
    cleanup(git);
    match moved {
        Ok(out) if out.success() => Ok(Restacked {
            branch: branch.to_owned(),
            old_tip: expected_tip.to_owned(),
            new_tip,
            new_base: new_base.to_owned(),
        }),
        Ok(_) => Err(ConnectorError::conflict(
            codes::STACK_DRIFT,
            format!("`{branch}` moved while it was being restacked; refresh the stack"),
        )),
        Err(e) => Err(e.into()),
    }
}

/// A non-conflict git failure with its (redacted, bounded) stderr.
fn git_failure(branch: &str, op: &str, stderr: &str) -> ConnectorError {
    let detail = tamma_core::redact::sanitize(stderr, 600);
    let code = if stderr.contains("tell me who you are") || stderr.contains("empty ident") {
        codes::GIT_IDENTITY
    } else {
        codes::GIT_FAILED
    };
    ConnectorError::coded(
        tamma_core::ErrorCode::Internal,
        code,
        format!("git {op} failed while restacking `{branch}`: {detail}"),
    )
    .with_detail(serde_json::json!({"branch": branch, "stderr": detail}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leg(b: &str, p: Option<&str>) -> LegSpec {
        LegSpec {
            branch: b.into(),
            parent: p.map(str::to_owned),
        }
    }

    #[test]
    fn orders_and_defaults_parents() {
        let o = order_legs(
            "main",
            &[leg("a", None), leg("b", None), leg("c", Some("a"))],
        )
        .unwrap();
        assert_eq!(
            o,
            vec![
                ("a".to_owned(), "main".to_owned()),
                ("b".to_owned(), "a".to_owned()),
                ("c".to_owned(), "a".to_owned())
            ]
        );
        // Declared out of order: still root-first.
        let o = order_legs("main", &[leg("b", Some("a")), leg("a", Some("main"))]).unwrap();
        assert_eq!(o[0].0, "a");
    }

    #[test]
    fn rejects_cycles_and_bad_edges() {
        let e = order_legs("main", &[leg("a", Some("b")), leg("b", Some("a"))]).unwrap_err();
        assert_eq!(e.stable_code(), Some(codes::STACK_CYCLE));
        assert!(order_legs("main", &[leg("a", Some("a"))]).is_err());
        assert!(order_legs("main", &[leg("a", Some("ghost"))]).is_err());
        assert!(order_legs("main", &[leg("a", None), leg("a", None)]).is_err());
        assert!(order_legs("main", &[leg("main", None)]).is_err());
        assert!(order_legs("main", &[leg("a..b", None)]).is_err());
    }
}

#[cfg(test)]
#[path = "../tests/unit/restack_errors.rs"]
mod restack_error_tests;
