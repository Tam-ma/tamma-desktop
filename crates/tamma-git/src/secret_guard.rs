//! Commit guard: Tamma never commits or pushes a secret.
//!
//! A commit or push is blocked when what it adds contains a secret value this process holds
//! or saved (matched against keyed fingerprints, never stored values), or when it adds a file
//! that conventionally holds secrets (`.env*`, private keys, files Tamma wrote a secret into) —
//! whatever `.gitignore` says now, so a later `.gitignore` change or `git add -f` does not
//! open a hole. Runs inside every `commit` / `push` Tamma itself runs (see
//! [`crate::runner::GitCmd`]) and behind the `tamma secrets check-staged` pre-commit hook.

use std::path::Path;

use crate::error::{GitError, Result};
use crate::runner::Git;

/// Why a commit or push was blocked. Names files, never values.
fn blocked(files: &[String], value: bool) -> GitError {
    let mut msg = String::from("Tamma blocked this because it would add a secret to Git");
    if !files.is_empty() {
        msg.push_str(&format!(" (secret file: {})", files.join(", ")));
    }
    if value {
        msg.push_str(" (a saved secret value appears in the changes)");
    }
    msg.push_str(". Remove it from the commit and keep it in the keychain or a git-ignored file.");
    GitError::Conflict(msg)
}

/// What a check found: the secret files it would add, and whether a held or saved value
/// appears in the added lines.
struct Finding {
    files: Vec<String>,
    value: bool,
}

impl Finding {
    /// For the person's own hook and CLI: names the files (never a value).
    fn named(self) -> GitError {
        blocked(&self.files, self.value)
    }

    /// For Tamma's own commits and pushes: the shared `REPO.BLOCKED_SECRET` error with its step
    /// and counts, and never a name (events and run records carry it).
    fn counted(self, what: crate::hygiene::Guarded) -> GitError {
        let counts = crate::hygiene::Counts {
            secret: self.files.len() as u64 + u64::from(self.value),
            ..Default::default()
        };
        GitError::SecretBlocked(crate::hygiene::Blocked {
            step_id: match what {
                crate::hygiene::Guarded::Commit => "hygiene-check",
                crate::hygiene::Guarded::Push => "push",
            },
            counts,
        })
    }
}

fn findings(names: &[u8], added: &[u8]) -> Option<Finding> {
    let mut files: Vec<String> = names
        .split(|b| *b == 0 || *b == b'\n')
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8_lossy(n).into_owned())
        // Tamma's own list (files Tamma wrote a secret into, too) and the shared secret-path
        // list the pre-commit hook uses (`tamma-sensitive-paths`).
        .filter(|n| {
            tamma_secrets::guard::is_secret_file(n)
                || tamma_sensitive_paths::is_secret_path(Path::new(n))
        })
        .collect();
    // A file can appear once per commit (and per merge parent): name it once.
    files.sort();
    files.dedup();
    let value = tamma_secrets::guard::content_has_secret(added);
    (!files.is_empty() || value).then_some(Finding { files, value })
}

/// Only the lines a diff adds (`+…`, not the `+++` header).
fn added_lines(patch: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in patch.split(|b| *b == b'\n') {
        if line.starts_with(b"+") && !line.starts_with(b"+++") {
            out.extend_from_slice(&line[1..]);
            out.push(b'\n');
        }
    }
    out
}

const DIFF: &[&str] = &["--no-ext-diff", "--no-textconv", "--no-color", "-U0"];

/// Checks what `git commit` would record: the index, or with `all` the tracked changes too.
/// The error names the secret files, for the person's own hook (`tamma secrets check-staged`).
pub fn check_staged(git: &Git, repo: &Path, all: bool) -> Result<()> {
    staged(git, repo, all)?.map_or(Ok(()), |f| Err(f.named()))
}

/// [`check_staged`] for a commit Tamma itself makes: fails with the shared
/// [`GitError::SecretBlocked`] (step and counts, no names).
pub fn guard_staged(git: &Git, repo: &Path, all: bool) -> Result<()> {
    staged(git, repo, all)?.map_or(Ok(()), |f| Err(f.counted(crate::hygiene::Guarded::Commit)))
}

fn staged(git: &Git, repo: &Path, all: bool) -> Result<Option<Finding>> {
    let scope: &[&str] = if all { &["HEAD"] } else { &["--cached"] };
    let names = git
        .cmd(repo)
        .arg("diff")
        .args(scope)
        .args(["--name-only", "-z", "--diff-filter=ACMRT", "--"])
        .run_allow_fail()?;
    let patch = git
        .cmd(repo)
        .arg("diff")
        .args(scope)
        .args(DIFF)
        .args(["--diff-filter=ACMRT", "--"])
        .run_allow_fail()?;
    // A repository without HEAD yet: fall back to the index.
    if !names.success() && all {
        return staged(git, repo, false);
    }
    Ok(findings(&names.stdout, &added_lines(&patch.stdout)))
}

/// Checks commits `base..head` (or, without `base`, everything `head` has that no remote has).
/// The error names the secret files.
pub fn check_range(git: &Git, repo: &Path, base: Option<&str>, head: &str) -> Result<()> {
    range(git, repo, base, head)?.map_or(Ok(()), |f| Err(f.named()))
}

/// [`check_range`] for a push Tamma itself makes: fails with the shared
/// [`GitError::SecretBlocked`] (step `push` and counts, no names).
pub fn guard_range(git: &Git, repo: &Path, base: Option<&str>, head: &str) -> Result<()> {
    range(git, repo, base, head)?.map_or(Ok(()), |f| Err(f.counted(crate::hygiene::Guarded::Push)))
}

fn range(git: &Git, repo: &Path, base: Option<&str>, head: &str) -> Result<Option<Finding>> {
    let range: Vec<String> = match base {
        Some(b) => vec![format!("{b}..{head}")],
        None => vec![head.to_owned(), "--not".into(), "--remotes".into()],
    };
    // `-m`: a merge commit is diffed against each parent, so a file or value added only in the
    // merge (an "evil merge") is seen. `-z`: names arrive raw, never quoted (`"clé.pem"`).
    let names = git
        .cmd(repo)
        .args([
            "log",
            "--format=",
            "-m",
            "-z",
            "--name-only",
            "--diff-filter=ACMRT",
        ])
        .args(&range)
        .arg("--")
        .run_allow_fail()?;
    let patch = git
        .cmd(repo)
        .args(["log", "--format=", "-m", "-p"])
        .args(DIFF)
        .args(&range)
        .arg("--")
        .run_allow_fail()?;
    Ok(findings(&names.stdout, &added_lines(&patch.stdout)))
}
