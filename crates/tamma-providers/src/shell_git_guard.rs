//! The check before a shell commit or push a person allowed (repo-hygiene PR 5).
//!
//! A `git commit` or `git push` from an agent's shell always asks (`git.commit.shell` /
//! `git.push.shell`, 101). When the person allows one anyway, this runs the same name-only
//! secret check as Tamma's `tamma_git_commit` / `tamma_git_push` first, and turns the answer
//! into a refusal when it finds a secret file or can't tell what the command does:
//!
//! * a commit: every file it could record, which is wider than the staged set because the same
//!   command may `git add` first: staged files, changes to tracked files, and untracked files
//!   that aren't ignored ([`hy::commit_candidates`]);
//! * a push: the commits it would send, against what the remote says it has
//!   ([`hy::push_range`]), for each refspec it names;
//! * anything Tamma can't read fails closed: `GIT_DIR` and its kin, `--git-dir`, an alias,
//!   plumbing that makes commits (`commit-tree`, `update-ref`, `stash create`, …), a push with
//!   options or refspecs it doesn't model, and a commit or push after other work in the same
//!   command (a check before the command runs can't see what that work does).
//!
//! Privacy: the refusal tells the agent counts, never names. Nothing here is logged.

use std::path::{Component, Path, PathBuf};

use tamma_decide::matrix::git_write::{
    is_git_executable, GitWriteKind, ShellGitWrite, SHELL_GIT_STEER,
};
use tamma_decide::matrix::shell_git_writes;
use tamma_git::hygiene::{self as hy, CheckOutcome};
use tamma_git::repo_guard;
use tamma_git::{Git, RepoIdentity};

use crate::driver::{ApprovalDecision, ApprovalRequest};

/// Why an allowed shell commit or push was refused. Closed codes, safe for events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// A file the commit could record looks like a secret.
    SecretStaged(u64),
    /// A commit the push would send adds a file that looks like a secret.
    SecretPushed(u64),
    /// Tamma can't tell what the command records or sends.
    Unreadable,
    /// The check couldn't run (no repository, no remote it could reach, too many commits).
    CheckFailed,
}

impl Blocked {
    pub fn code(self) -> &'static str {
        match self {
            Blocked::SecretStaged(_) => "secret_staged",
            Blocked::SecretPushed(_) => "secret_pushed",
            Blocked::Unreadable => "unreadable",
            Blocked::CheckFailed => "check_failed",
        }
    }

    /// What the agent is told instead of the person's "Allow".
    pub fn message(self) -> String {
        let tools = "Commit with the tamma_git_commit tool and push with tamma_git_push: \
they check for secret files first.";
        match self {
            Blocked::SecretStaged(n) => format!(
                "Tamma didn't run this commit: {n} file(s) it could record look like secrets \
(.env, keys, ...), staged, changed or not ignored. Keep them out of git: unstage them and add \
them to .gitignore. {tools}"
            ),
            Blocked::SecretPushed(n) => format!(
                "Tamma didn't run this push: the commits it would send add {n} file(s) that \
look like secrets (.env, keys, ...). Take them out of those commits first. {tools}"
            ),
            Blocked::Unreadable => format!(
                "Tamma didn't run this git command: it can't tell what it records or sends (a \
GIT_DIR or --git-dir, an alias, plumbing like commit-tree, push options or refspecs it doesn't \
check, or other commands before it in the same line), so it can't check it for secret files. \
Run a plain git commit or git push on its own. {tools}"
            ),
            Blocked::CheckFailed => format!(
                "Tamma didn't run this git command: its secret-file check couldn't run here (no \
repository, no remote it could reach, or too many commits). {tools}"
            ),
        }
    }
}

/// A refusal of a shell commit or push also tells the agent to use Tamma's checked tools.
pub fn steer(
    decision: ApprovalDecision,
    req: &ApprovalRequest,
    env: &tamma_decide::matrix::InheritedEnv,
) -> ApprovalDecision {
    match decision {
        ApprovalDecision::Deny { reason } if commits_or_pushes(req, env) => {
            ApprovalDecision::deny(format!("{reason}. {SHELL_GIT_STEER}"))
        }
        other => other,
    }
}

/// Whether a shell request commits or pushes (or may, through an alias or text Tamma can't
/// split). `env` is the environment the agent's shell inherits (the turn's
/// [`crate::approvals::ReadPolicy::shell_env`]).
pub fn commits_or_pushes(req: &ApprovalRequest, env: &tamma_decide::matrix::InheritedEnv) -> bool {
    // Judged as the gate judges it: an ACP `execute` tool is the command line it runs.
    let req = &*crate::tool_actions::canonical(req);
    let Some(command) = crate::env_access::shell_command_text(req) else {
        return false;
    };
    match shell_git_writes(&command, Path::new("/"), env) {
        Some(writes) => !writes.is_empty(),
        None => names_git(&command),
    }
}

/// Whether a shell request a person allowed may run. `root` is the turn's folder; the request's
/// own `cwd`, when it has one, must be inside it. `env` is the environment the agent's shell
/// inherits: a `GIT_DIR` there points git at another repository.
pub fn check_request(
    root: Option<&Path>,
    req: &ApprovalRequest,
    env: &tamma_decide::matrix::InheritedEnv,
) -> Result<(), Blocked> {
    let req = &*crate::tool_actions::canonical(req);
    let Some(command) = crate::env_access::shell_command_text(req) else {
        return Ok(());
    };
    let cwd = root
        .and_then(|r| tamma_core::paths::canonicalize(r).ok())
        .and_then(|root| match req.input.get("cwd") {
            None | Some(serde_json::Value::Null) => Some(root),
            Some(v) => v.as_str().and_then(|s| inside(&root, s)),
        });
    check(&command, cwd.as_deref(), env)
}

fn inside(root: &Path, arg: &str) -> Option<PathBuf> {
    let path = root.join(arg);
    if path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    tamma_core::paths::canonicalize(path)
        .ok()
        .filter(|p| p.starts_with(root))
}

/// Whether the shell `command`, started in `cwd`, may run. `None` for `cwd`: Tamma doesn't know
/// where it runs, so any commit or push in it fails closed.
pub fn check(
    command: &str,
    cwd: Option<&Path>,
    env: &tamma_decide::matrix::InheritedEnv,
) -> Result<(), Blocked> {
    let writes = match cwd {
        Some(cwd) => shell_git_writes(command, cwd, env),
        None => shell_git_writes(command, Path::new("/"), env).map(|ws| {
            ws.into_iter()
                .map(|w| ShellGitWrite { dir: None, ..w })
                .collect()
        }),
    };
    let Some(writes) = writes else {
        // A command Tamma can't split: if git may be in it, it can't be checked.
        return if names_git(command) {
            Err(Blocked::Unreadable)
        } else {
            Ok(())
        };
    };
    if writes.is_empty() {
        return Ok(());
    }
    let git = Git::system().map_err(|_| Blocked::CheckFailed)?;
    for w in &writes {
        check_write(&git, w)?;
    }
    Ok(())
}

fn check_write(git: &Git, w: &ShellGitWrite) -> Result<(), Blocked> {
    let Some(dir) = w.dir.as_deref() else {
        return Err(Blocked::Unreadable);
    };
    match w.kind {
        GitWriteKind::Alias => {
            if w.after_other_work {
                return Err(Blocked::Unreadable);
            }
            // Git never lets an alias replace a builtin; a word with no alias is an add-on
            // program (`git lfs`), which is outside this check like any other program.
            let out = git
                .cmd(dir)
                .args(["config", "--get", &format!("alias.{}", w.subcommand)])
                .run_allow_fail()
                .map_err(|_| Blocked::CheckFailed)?;
            match out.code {
                Some(1) => Ok(()),
                Some(0) => Err(Blocked::Unreadable),
                _ => Err(Blocked::CheckFailed),
            }
        }
        GitWriteKind::CommitPlumbing => Err(Blocked::Unreadable),
        GitWriteKind::Commit => {
            if w.after_other_work {
                return Err(Blocked::Unreadable);
            }
            let git = repo_guard::for_checks(git, dir, false).map_err(|_| Blocked::CheckFailed)?;
            let repo = RepoIdentity::discover(&git, dir).map_err(|_| Blocked::CheckFailed)?;
            let set =
                hy::commit_candidates(&git, &repo.toplevel).map_err(|_| Blocked::CheckFailed)?;
            let (report, _) = set.check(CheckOutcome::SecretStaged);
            match report.counts.secret {
                0 => Ok(()),
                n => Err(Blocked::SecretStaged(n)),
            }
        }
        GitWriteKind::Push => {
            if w.after_other_work || w.subcommand != "push" {
                return Err(Blocked::Unreadable);
            }
            let targets = push_targets(&w.args).ok_or(Blocked::Unreadable)?;
            // `ls-remote` runs here, outside the agent's sandbox: no program the checkout's
            // own settings name.
            let git = repo_guard::for_checks(git, dir, true).map_err(|_| Blocked::CheckFailed)?;
            let empty_hooks = tempfile::tempdir().map_err(|_| Blocked::CheckFailed)?;
            for (remote, src, dest) in targets {
                let target = hy::push_target_for(
                    &git,
                    dir,
                    remote.as_deref(),
                    src.as_deref(),
                    dest.as_deref(),
                    empty_hooks.path(),
                )
                .map_err(|_| Blocked::CheckFailed)?;
                let range = hy::push_range(&git, dir, &target).map_err(|_| Blocked::CheckFailed)?;
                let (report, _) = range.changes.check(CheckOutcome::SecretStaged);
                if report.counts.secret > 0 {
                    return Err(Blocked::SecretPushed(report.counts.secret));
                }
            }
            Ok(())
        }
    }
}

/// Push options that change neither what is sent nor where.
fn inert_push_option(arg: &str) -> bool {
    matches!(
        arg,
        "-u" | "--set-upstream"
            | "-q"
            | "--quiet"
            | "-v"
            | "--verbose"
            | "--progress"
            | "--no-progress"
            | "--porcelain"
            | "-n"
            | "--dry-run"
            | "--atomic"
            | "--no-verify"
            | "--no-atomic"
            | "--no-follow-tags"
            | "--recurse-submodules=no"
            | "--no-recurse-submodules"
    )
}

type Target = (Option<String>, Option<String>, Option<String>);

/// `git push` words as (remote, source, destination) per refspec. `None` for anything this
/// check doesn't model: other options, wildcards, a forced (`+`) refspec, a URL or path as the
/// remote. A deletion (`:dest`) sends no commits and is left out.
fn push_targets(args: &[String]) -> Option<Vec<Target>> {
    let mut positional = Vec::new();
    for a in args {
        if a.starts_with('-') {
            if !inert_push_option(a) {
                return None;
            }
        } else {
            positional.push(a.as_str());
        }
    }
    let Some((remote, refspecs)) = positional.split_first() else {
        return Some(vec![(None, None, None)]);
    };
    if remote.contains([':', '/', '\\']) || *remote == "." {
        return None;
    }
    let remote = Some((*remote).to_owned());
    if refspecs.is_empty() {
        return Some(vec![(remote, None, None)]);
    }
    let mut out = Vec::new();
    for spec in refspecs {
        if spec.contains('*') || spec.starts_with('+') || spec.starts_with('^') {
            return None;
        }
        let (src, dest) = match spec.split_once(':') {
            Some((_, dest)) if dest.trim().is_empty() => return None,
            Some(("", _)) => continue,
            Some((src, dest)) => (
                src,
                Some(if dest.starts_with("refs/") {
                    dest.to_owned()
                } else {
                    format!("refs/heads/{dest}")
                }),
            ),
            None => (*spec, None),
        };
        out.push((remote.clone(), Some(src.to_owned()), dest));
    }
    Some(out)
}

/// Whether `git` appears as a word anywhere in `command`.
fn names_git(command: &str) -> bool {
    command
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
        .any(is_git_executable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn push_words() {
        let s = |x: &str| Some(x.to_owned());
        assert_eq!(push_targets(&[]), Some(vec![(None, None, None)]));
        assert_eq!(
            push_targets(&v("-u origin HEAD")),
            Some(vec![(s("origin"), s("HEAD"), None)])
        );
        assert_eq!(
            push_targets(&v("origin feature:main")),
            Some(vec![(s("origin"), s("feature"), s("refs/heads/main"))])
        );
        assert_eq!(push_targets(&v("origin :old")), Some(vec![]));
        for bad in [
            "--all",
            "--mirror",
            "--tags",
            "origin +feature",
            "origin refs/heads/*:refs/heads/*",
            "https://example.com/x.git feature",
            "../other feature",
            "--repo=origin",
            "-o ci.skip",
            "origin feature:",
        ] {
            assert_eq!(push_targets(&v(bad)), None, "{bad}");
        }
    }

    #[test]
    fn names_git_as_a_word() {
        assert!(names_git("cd x && git commit"));
        assert!(names_git("/usr/bin/git push"));
        assert!(!names_git("echo digit"));
        assert!(!names_git("gitk"));
    }
}
