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

fn verdict(names: &[u8], added: &[u8]) -> Result<()> {
    let files: Vec<String> = names
        .split(|b| *b == 0 || *b == b'\n')
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .filter(|n| tamma_secrets::guard::is_secret_file(n))
        .collect();
    let value = tamma_secrets::guard::content_has_secret(added);
    if files.is_empty() && !value {
        Ok(())
    } else {
        Err(blocked(&files, value))
    }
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
pub fn check_staged(git: &Git, repo: &Path, all: bool) -> Result<()> {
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
        return check_staged(git, repo, false);
    }
    verdict(&names.stdout, &added_lines(&patch.stdout))
}

/// Checks commits `base..head` (or, without `base`, everything `head` has that no remote has).
pub fn check_range(git: &Git, repo: &Path, base: Option<&str>, head: &str) -> Result<()> {
    let range: Vec<String> = match base {
        Some(b) => vec![format!("{b}..{head}")],
        None => vec![head.to_owned(), "--not".into(), "--remotes".into()],
    };
    let names = git
        .cmd(repo)
        .args(["log", "--format=", "--name-only", "--diff-filter=ACMRT"])
        .args(&range)
        .arg("--")
        .run_allow_fail()?;
    let patch = git
        .cmd(repo)
        .args(["log", "--format=", "-p"])
        .args(DIFF)
        .args(&range)
        .arg("--")
        .run_allow_fail()?;
    verdict(&names.stdout, &added_lines(&patch.stdout))
}
