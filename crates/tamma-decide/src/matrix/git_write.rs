//! Shell git commands that make a commit or push one (repo-hygiene PR 5).
//!
//! An agent that runs `git commit` or `git push` in its own shell skips the staged-secret check
//! of Tamma's `tamma_git_commit` / `tamma_git_push` tools. The matcher puts every such command
//! at `git.commit.shell` / `git.push.shell` (101, always asks), and the approval path runs the
//! same check before a command a person allowed anyway ([`shell_git_writes`]).
//!
//! Everything here reads words only: no file is opened and no program runs.
//!
//! [`shell_git_writes`]: super::shell_git_writes

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// The matrix action for a commit an agent makes in its shell.
pub const GIT_COMMIT_SHELL: &str = "git.commit.shell";
/// The matrix action for a push an agent makes in its shell.
pub const GIT_PUSH_SHELL: &str = "git.push.shell";

/// Told to the agent with a refusal of a shell commit or push.
pub const SHELL_GIT_STEER: &str = "Tamma doesn't run git commit or git push from an agent's \
shell. Use the tamma_git_commit tool to commit (with push: true to push after) or \
tamma_git_push to push: they check first that no secret file (.env, keys, ...) goes into git.";

/// What a git command does to history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitWriteKind {
    /// It records what is staged (`git commit`, and `merge`/`cherry-pick`/`revert`/`rebase`/
    /// `am --continue`, which commit the index).
    Commit,
    /// It makes a commit some other way (`commit-tree`, `update-ref`, stash writes,
    /// `fast-import`, `replace`, `am`): Tamma can't tell what it records.
    CommitPlumbing,
    /// It sends commits to a remote (`push`, `send-pack`, `http-push`, `subtree push`).
    Push,
    /// A subcommand git doesn't have: an alias from git config (which may commit or push), or
    /// an add-on program (`git lfs`). Only [`super::shell_git_writes`] reports it; the
    /// approval check looks the alias up.
    Alias,
}

impl GitWriteKind {
    /// The matrix action that asks for it.
    pub fn action_id(self) -> &'static str {
        match self {
            Self::Commit | Self::CommitPlumbing | Self::Alias => GIT_COMMIT_SHELL,
            Self::Push => GIT_PUSH_SHELL,
        }
    }
}

/// Identify Git and its directly invoked builtins, including Windows executable names.
pub fn is_git_executable(program: &str) -> bool {
    git_entry(program).is_some()
}

fn git_entry(program: &str) -> Option<Option<String>> {
    let name = program.rsplit(['/', '\\']).next()?;
    let name = name
        .rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
        .map_or(name, |(base, _)| base);
    if name.eq_ignore_ascii_case("git") {
        return Some(None);
    }
    let (prefix, sub) = name.split_at_checked(4)?;
    if !prefix.eq_ignore_ascii_case("git-") {
        return None;
    }
    let sub = sub.to_ascii_lowercase();
    is_git_builtin(&sub).then_some(Some(sub))
}

/// Give the main executable and its directly invoked builtins one common argv shape.
pub fn git_argv(argv: &[String]) -> Option<Cow<'_, [String]>> {
    match git_entry(argv.first()?)? {
        None => Some(Cow::Borrowed(argv)),
        Some(sub) => {
            let mut words = Vec::with_capacity(argv.len() + 1);
            words.extend(["git".to_owned(), sub]);
            words.extend_from_slice(&argv[1..]);
            Some(Cow::Owned(words))
        }
    }
}

/// What `argv` (`git`, its subcommand, then the subcommand's words, with git's own global
/// options already peeled) does to history, if it commits or pushes.
pub fn git_write_kind(argv: &[String]) -> Option<GitWriteKind> {
    let argv = git_argv(argv)?;
    let sub = argv.get(1)?.as_str();
    let rest = &argv[2..];
    let has = |names: &[&str]| rest.iter().any(|a| names.contains(&a.as_str()));
    match sub {
        "commit" => Some(GitWriteKind::Commit),
        "merge" | "cherry-pick" | "revert" | "rebase" if has(&["--continue"]) => {
            Some(GitWriteKind::Commit)
        }
        "am" if has(&["--continue", "--resolved", "-r"]) => Some(GitWriteKind::Commit),
        "am" if has(&["--abort", "--quit", "--skip", "--show-current-patch"]) => None,
        "am" => Some(GitWriteKind::CommitPlumbing),
        "commit-tree" | "update-ref" | "fast-import" => Some(GitWriteKind::CommitPlumbing),
        "replace" if has(&["-l", "--list", "-d", "--delete"]) => None,
        "replace" => Some(GitWriteKind::CommitPlumbing),
        "stash" => match rest.first().map(String::as_str) {
            None | Some("create" | "store" | "push" | "save") => Some(GitWriteKind::CommitPlumbing),
            Some(option) if option.starts_with('-') => Some(GitWriteKind::CommitPlumbing),
            _ => None,
        },
        "push" | "send-pack" | "http-push" => Some(GitWriteKind::Push),
        "subtree" if has(&["push"]) => Some(GitWriteKind::Push),
        "notes" => {
            let mut args = rest.iter();
            while let Some(arg) = args.next() {
                if arg == "--ref" {
                    args.next();
                } else if !arg.starts_with('-') {
                    return matches!(
                        arg.as_str(),
                        "add" | "append" | "edit" | "copy" | "remove" | "prune" | "merge"
                    )
                    .then_some(GitWriteKind::CommitPlumbing);
                }
            }
            None
        }
        _ => None,
    }
}

/// One commit or push in a shell command, and where it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellGitWrite {
    pub kind: GitWriteKind,
    /// The folder git runs in (`cd`, `git -C` and `env -C` applied). `None` when Tamma can't
    /// read it: a `cd` it can't follow, `GIT_DIR` and its kin, `--git-dir`, `--work-tree`, an
    /// alias from `-c alias.*`, any other git option it doesn't know, or a word that is
    /// expanded only when the command runs. A check of such a command fails closed.
    pub dir: Option<PathBuf>,
    /// The git subcommand (`commit`, `push`, `send-pack`, …).
    pub subcommand: String,
    /// The subcommand's own words (after `git <subcommand>`), for a push's remote and refspecs.
    pub args: Vec<String>,
    /// An earlier part of the same command may change what this one records or sends: anything
    /// but `cd`, `echo`/`printf`/`true`/`pwd` with no redirect, git reads, plain `git add`
    /// and pushes checked here. A check before the command runs can't see what a previous commit
    /// or other write to history does, so it fails closed.
    pub after_other_work: bool,
}

/// Git subcommands that change no ref and stage nothing a full-worktree check misses.
pub(crate) fn keeps_refs(argv: &[String]) -> bool {
    match argv.get(1).map(String::as_str) {
        Some("status" | "diff" | "log" | "show" | "ls-files" | "rev-parse" | "version") => true,
        Some("add") => !argv[2..].iter().take_while(|arg| *arg != "--").any(|arg| {
            arg.starts_with("--f")
                || arg
                    .strip_prefix('-')
                    .is_some_and(|flags| !flags.starts_with('-') && flags.contains('f'))
        }),
        Some("remote") => argv
            .get(2)
            .is_none_or(|arg| matches!(arg.as_str(), "-v" | "get-url")),
        Some("config") => matches!(
            argv.get(2).map(String::as_str),
            Some("--get" | "--list" | "-l")
        ),
        _ => false,
    }
}

/// Git's own subcommands. Git never lets an alias replace one, so only another word can be an
/// alias. A builtin missing here only costs the approval check one config lookup.
pub(crate) fn is_git_builtin(sub: &str) -> bool {
    matches!(
        sub,
        "add"
            | "am"
            | "annotate"
            | "apply"
            | "archive"
            | "bisect"
            | "blame"
            | "branch"
            | "bundle"
            | "cat-file"
            | "check-attr"
            | "check-ignore"
            | "check-mailmap"
            | "check-ref-format"
            | "checkout"
            | "checkout-index"
            | "cherry"
            | "cherry-pick"
            | "clean"
            | "clone"
            | "column"
            | "commit"
            | "commit-graph"
            | "commit-tree"
            | "config"
            | "count-objects"
            | "describe"
            | "diff"
            | "diff-files"
            | "diff-index"
            | "diff-tree"
            | "difftool"
            | "fast-export"
            | "fast-import"
            | "fetch"
            | "fetch-pack"
            | "filter-branch"
            | "for-each-ref"
            | "format-patch"
            | "fsck"
            | "gc"
            | "grep"
            | "hash-object"
            | "help"
            | "http-push"
            | "index-pack"
            | "init"
            | "interpret-trailers"
            | "log"
            | "ls-files"
            | "ls-remote"
            | "ls-tree"
            | "maintenance"
            | "merge"
            | "merge-base"
            | "merge-file"
            | "merge-tree"
            | "mergetool"
            | "mktag"
            | "mktree"
            | "mv"
            | "name-rev"
            | "notes"
            | "pack-objects"
            | "prune"
            | "pull"
            | "push"
            | "range-diff"
            | "read-tree"
            | "rebase"
            | "reflog"
            | "remote"
            | "repack"
            | "replace"
            | "request-pull"
            | "rerere"
            | "reset"
            | "restore"
            | "rev-list"
            | "rev-parse"
            | "revert"
            | "rm"
            | "send-pack"
            | "shortlog"
            | "show"
            | "show-branch"
            | "show-ref"
            | "sparse-checkout"
            | "stash"
            | "status"
            | "stripspace"
            | "submodule"
            | "subtree"
            | "switch"
            | "symbolic-ref"
            | "tag"
            | "unpack-objects"
            | "update-index"
            | "update-ref"
            | "var"
            | "verify-commit"
            | "verify-pack"
            | "verify-tag"
            | "version"
            | "whatchanged"
            | "worktree"
            | "write-tree"
    )
}

/// Shell programs that change nothing when run with no redirect.
pub(crate) fn inert_program(cmd0: &str) -> bool {
    matches!(cmd0, "echo" | "printf" | "true" | ":" | "pwd")
}

/// Git's global options that change nothing a commit records or a push sends.
fn inert_global_option(arg: &str) -> bool {
    matches!(
        arg,
        "--no-pager"
            | "-p"
            | "-P"
            | "--paginate"
            | "--no-replace-objects"
            | "--literal-pathspecs"
            | "--glob-pathspecs"
            | "--noglob-pathspecs"
            | "--icase-pathspecs"
            | "--no-optional-locks"
            | "--no-advice"
            | "--no-lazy-fetch"
    )
}

/// A word the shell expands only when it runs.
fn dynamic(word: &str) -> bool {
    word.contains(['$', '`'])
}

/// The Git command and the information available to check it before it runs.
#[derive(Debug)]
pub struct GitPreflightArgs {
    /// The directory to inspect, absent when an option or wrapper changes what Git sees.
    pub dir: Option<PathBuf>,
    /// Git's argv with the global options removed.
    pub argv: Vec<String>,
    /// An option may have hidden or changed the meaning of the subcommand.
    pub unparsed: bool,
}

/// Peels Git's global options, tracking the directory independently of whether the command
/// could be parsed. Known options can make a write uncheckable without affecting a read.
pub fn peel_for_check(argv: &[String], base: Option<PathBuf>) -> GitPreflightArgs {
    let mut dir = base;
    let mut readable = true;
    let mut unparsed = false;
    let mut i = 1;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !arg.starts_with('-') {
            break;
        }
        if arg == "-C" {
            match argv.get(i + 1) {
                Some(d) if !dynamic(d) && !d.starts_with('~') => {
                    dir = dir.map(|b| join(&b, d));
                }
                Some(_) => readable = false,
                None => unparsed = true,
            }
            i += 2;
            continue;
        }
        let kv = if arg == "-c" {
            i += 1;
            argv.get(i).map(String::as_str)
        } else {
            arg.strip_prefix("-c").filter(|r| !r.is_empty())
        };
        if arg.starts_with("-c") {
            unparsed |= kv.is_none();
            // Only overrides the classifier already recognizes as safe can be left out of
            // the preflight command. Other overrides can change the repository or refspec.
            readable &= kv.is_some_and(|kv| {
                let (key, value) = kv.split_once('=').unwrap_or((kv, ""));
                let key = key.trim().to_ascii_lowercase();
                !dynamic(kv)
                    && !key.starts_with("push.")
                    && (super::matcher::is_safe_git_config_key(&key)
                        || super::matcher::is_safe_git_config_key_value(&key, Some(value)))
            });
            i += 1;
            continue;
        }
        if matches!(arg, "--version" | "-v" | "--help" | "-h") {
            let sub = if matches!(arg, "--version" | "-v") {
                "version"
            } else {
                "help"
            };
            return GitPreflightArgs {
                dir: dir.filter(|_| readable),
                argv: vec!["git".to_owned(), sub.to_owned()],
                unparsed,
            };
        }
        if inert_global_option(arg) {
            i += 1;
            continue;
        }
        readable = false;
        if arg == "--bare" {
            i += 1;
            continue;
        }
        let (option, value) = arg
            .split_once('=')
            .map_or((arg, None), |(key, value)| (key, Some(value)));
        match option {
            "--git-dir" | "--work-tree" | "--namespace" | "--config-env" => {}
            "--attr-source" | "--super-prefix" | "--exec-path" => unparsed = true,
            _ => {
                unparsed = true;
                break;
            }
        }
        if value.is_none() && option != "--exec-path" {
            unparsed |= argv.get(i + 1).is_none();
            i += 1;
        }
        i += 1;
    }
    let mut rest = vec!["git".to_owned()];
    rest.extend(argv.iter().skip(i).cloned());
    GitPreflightArgs {
        dir: dir.filter(|_| readable && !unparsed),
        argv: rest,
        unparsed,
    }
}

fn join(base: &Path, d: &str) -> PathBuf {
    if Path::new(d).is_absolute() {
        PathBuf::from(d)
    } else {
        base.join(d)
    }
}

/// The variables that send git at another repository, index, object store or config.
pub(crate) fn redirects_git(name: &str) -> bool {
    name.starts_with("GIT_")
        || matches!(
            name,
            "HOME" | "XDG_CONFIG_HOME" | "PATH" | "BASH_ENV" | "ENV"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn kinds() {
        for (cmd, want) in [
            ("git commit -m x", Some(GitWriteKind::Commit)),
            ("git commit --amend --no-edit", Some(GitWriteKind::Commit)),
            ("git rebase --continue", Some(GitWriteKind::Commit)),
            ("git cherry-pick --continue", Some(GitWriteKind::Commit)),
            ("git am --continue", Some(GitWriteKind::Commit)),
            ("git am 0001.patch", Some(GitWriteKind::CommitPlumbing)),
            ("git am --abort", None),
            ("git notes show", None),
            (
                "git commit-tree abc -p HEAD -m x",
                Some(GitWriteKind::CommitPlumbing),
            ),
            (
                "git update-ref refs/heads/main abc",
                Some(GitWriteKind::CommitPlumbing),
            ),
            ("git stash create", Some(GitWriteKind::CommitPlumbing)),
            ("git stash store abc", Some(GitWriteKind::CommitPlumbing)),
            ("git stash push -m wip", Some(GitWriteKind::CommitPlumbing)),
            ("git stash", Some(GitWriteKind::CommitPlumbing)),
            (
                "git replace --graft a b",
                Some(GitWriteKind::CommitPlumbing),
            ),
            ("git replace -l", None),
            ("git fast-import", Some(GitWriteKind::CommitPlumbing)),
            ("git push", Some(GitWriteKind::Push)),
            ("git send-pack origin main", Some(GitWriteKind::Push)),
            (
                "git subtree push --prefix x origin main",
                Some(GitWriteKind::Push),
            ),
            ("git rebase main", None),
            ("git merge feature", None),
            ("git status", None),
            ("/usr/bin/git commit -m x", Some(GitWriteKind::Commit)),
            ("gitk commit", None),
        ] {
            assert_eq!(git_write_kind(&v(cmd)), want, "{cmd}");
        }
    }

    #[test]
    fn peel_reads_only_options_that_keep_the_repository() {
        let base = Some(PathBuf::from("/home/dev/run"));
        let parsed = peel_for_check(
            &v("git -C app -c user.name=x --no-pager commit -m x"),
            base.clone(),
        );
        assert_eq!(parsed.dir, Some(PathBuf::from("/home/dev/run/app")));
        assert_eq!(parsed.argv, v("git commit -m x"));
        assert!(!parsed.unparsed);
        for cmd in [
            "git --git-dir=/tmp/x commit -m x",
            "git --work-tree /tmp commit -m x",
            "git -c alias.ci=commit ci -m x",
            "git -calias.ci=commit ci -m x",
            "git -C $DIR commit -m x",
            "git --bare commit",
            "git --namespace x push",
        ] {
            let parsed = peel_for_check(&v(cmd), base.clone());
            assert_eq!(parsed.dir, None, "{cmd}");
            assert!(!parsed.unparsed, "{cmd}");
        }
    }

    #[test]
    fn directory_overrides_are_distinct_from_unparsed_commands() {
        let parsed = peel_for_check(&v("git --git-dir=.git status"), None);
        assert!(parsed.dir.is_none());
        assert!(!parsed.unparsed);
        assert_eq!(parsed.argv, v("git status"));

        for command in [
            "git --unknown add commit -m x",
            "git --attr-source HEAD status",
            "git --super-prefix dir/ status",
            "git --exec-path=other status",
        ] {
            assert!(peel_for_check(&v(command), None).unparsed);
        }
        for (option, subcommand) in [
            ("--version", "version"),
            ("-v", "version"),
            ("--help", "help"),
        ] {
            let parsed = peel_for_check(&v(&format!("git {option}")), None);
            assert!(!parsed.unparsed);
            assert_eq!(parsed.argv, v(&format!("git {subcommand}")));
        }
    }
}
