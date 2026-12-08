//! Tamma's own commits and pushes never carry a secret value or a secret file.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use tamma_git::runner::Git;

fn repo() -> (tempfile::TempDir, Git) {
    let dir = tempfile::tempdir().unwrap();
    let git = Git::system().unwrap();
    git.cmd(dir.path()).args(["init", "-q"]).run().unwrap();
    std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    git.cmd(dir.path())
        .args(["add", "README.md"])
        .run()
        .unwrap();
    commit(&git, dir.path(), "first").unwrap();
    (dir, git)
}

fn commit(git: &Git, dir: &Path, msg: &str) -> tamma_git::error::Result<()> {
    git.cmd(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            msg,
        ])
        .run()
        .map(|_| ())
}

#[test]
fn env_files_are_blocked_even_after_gitignore_changes() {
    let (dir, git) = repo();
    std::fs::write(dir.path().join(".gitignore"), ".env\n").unwrap();
    std::fs::write(dir.path().join(".env"), "A=1\n").unwrap();
    git.cmd(dir.path())
        .args(["add", "-f", ".env", ".gitignore"])
        .run()
        .unwrap();
    // Tamma's own commit: the shared blocked-secret error (step and counts, never a name).
    let err = commit(&git, dir.path(), "oops").unwrap_err();
    assert_eq!(err.stable_code(), Some("REPO.BLOCKED_SECRET"));
    assert!(
        !err.to_string().contains(".env"),
        "the error never names the file"
    );
    // The person's own hook check names it.
    let named = tamma_git::secret_guard::check_staged(&git, dir.path(), false)
        .unwrap_err()
        .to_string();
    assert!(
        named.contains(".env"),
        "the hook check names the secret file"
    );
    // Un-ignoring it does not help.
    std::fs::write(dir.path().join(".gitignore"), "").unwrap();
    git.cmd(dir.path())
        .args(["add", ".gitignore"])
        .run()
        .unwrap();
    assert!(commit(&git, dir.path(), "oops").is_err());
    // Examples are fine.
    git.cmd(dir.path())
        .args(["rm", "-q", "--cached", ".env"])
        .run()
        .unwrap();
    std::fs::write(dir.path().join(".env.example"), "A=\n").unwrap();
    git.cmd(dir.path())
        .args(["add", ".env.example"])
        .run()
        .unwrap();
    commit(&git, dir.path(), "example").unwrap();
}

#[test]
fn known_values_and_fingerprints_are_blocked() {
    let (dir, git) = repo();
    let _held = tamma_secrets::SecretValue::new("commit-guard-marker-0042").unwrap();
    std::fs::write(
        dir.path().join("config.ts"),
        "const k = 'commit-guard-marker-0042';\n",
    )
    .unwrap();
    git.cmd(dir.path())
        .args(["add", "config.ts"])
        .run()
        .unwrap();
    let err = commit(&git, dir.path(), "leak").unwrap_err().to_string();
    assert!(
        !err.contains("commit-guard-marker"),
        "the error never echoes the value"
    );
    // `commit -a` style (tracked changes) is checked too.
    git.cmd(dir.path()).args(["reset", "-q"]).run().unwrap();
    std::fs::write(dir.path().join("README.md"), "fp-only-saved-value-9911\n").unwrap();
    // Saved earlier (fingerprint only, no value held in this process).
    tamma_secrets::guard::add_fingerprint("fp-only-saved-value-9911");
    let all = git
        .cmd(dir.path())
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-qam",
            "x",
        ])
        .run();
    assert!(all.is_err());
    // Removing a secret is allowed.
    std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    std::fs::remove_file(dir.path().join("config.ts")).unwrap();
    commit(&git, dir.path(), "nothing").ok();
}

#[test]
fn outgoing_commits_are_checked_before_a_push() {
    let (dir, git) = repo();
    let base = String::from_utf8(
        git.cmd(dir.path())
            .args(["rev-parse", "HEAD"])
            .run()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    // Commit a key file with plumbing that bypasses the guard (as a user might, outside Tamma).
    std::fs::write(dir.path().join("deploy.pem"), "k\n").unwrap();
    let _ = tamma_core::process::Cmd::new("git")
        .current_dir(dir.path())
        .args(["add", "deploy.pem"])
        .status();
    let _ = tamma_core::process::Cmd::new("git")
        .current_dir(dir.path())
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-qm",
            "k",
        ])
        .status();
    let err = tamma_git::secret_guard::check_range(&git, dir.path(), Some(&base), "HEAD")
        .unwrap_err()
        .to_string();
    assert!(err.contains("deploy.pem"));
    let push = git
        .cmd(dir.path())
        .args(["push", "origin", "HEAD"])
        .run()
        .unwrap_err();
    assert_eq!(push.stable_code(), Some("REPO.BLOCKED_SECRET"));
    assert_eq!(push.data().unwrap()["step_id"], "push");
    assert!(
        !push.to_string().contains("deploy.pem"),
        "Tamma's push block names no file"
    );
}

fn plain_git(dir: &Path, args: &[&str]) {
    // Plumbing outside Tamma's guarded runner, as a person might run it.
    let ok = tamma_core::process::Cmd::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn head(git: &Git, dir: &Path) -> String {
    String::from_utf8(
        git.cmd(dir)
            .args(["rev-parse", "HEAD"])
            .run()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned()
}

#[test]
fn a_secret_added_only_in_a_merge_or_under_an_unusual_name_is_found() {
    let (dir, git) = repo();
    let base = head(&git, dir.path());
    plain_git(dir.path(), &["checkout", "-q", "-b", "side"]);
    std::fs::write(dir.path().join("side.txt"), "side\n").unwrap();
    plain_git(dir.path(), &["add", "side.txt"]);
    plain_git(dir.path(), &["commit", "-qm", "side"]);
    plain_git(dir.path(), &["checkout", "-q", "-"]);
    std::fs::write(dir.path().join("main.txt"), "main\n").unwrap();
    plain_git(dir.path(), &["add", "main.txt"]);
    plain_git(dir.path(), &["commit", "-qm", "main"]);
    // The merge itself adds a key file and a saved value that neither parent has.
    plain_git(
        dir.path(),
        &["merge", "-q", "--no-commit", "--no-ff", "side"],
    );
    std::fs::write(dir.path().join(".env.production"), "A=1\n").unwrap();
    tamma_secrets::guard::add_fingerprint("evil-merge-saved-value-5150");
    std::fs::write(
        dir.path().join("README.md"),
        "evil-merge-saved-value-5150\n",
    )
    .unwrap();
    plain_git(dir.path(), &["add", "-f", ".env.production", "README.md"]);
    plain_git(dir.path(), &["commit", "-qm", "merge", "--no-verify"]);
    let named = tamma_git::secret_guard::check_range(&git, dir.path(), Some(&base), "HEAD")
        .unwrap_err()
        .to_string();
    assert!(
        named.contains(".env.production"),
        "the merge's own file is seen"
    );
    assert!(
        named.contains("saved secret value"),
        "the merge's own lines are seen"
    );
    assert!(!named.contains("evil-merge-saved"));
    let err =
        tamma_git::secret_guard::guard_range(&git, dir.path(), Some(&base), "HEAD").unwrap_err();
    assert_eq!(err.stable_code(), Some("REPO.BLOCKED_SECRET"));

    // A key file whose name git would quote (non-ASCII) is still recognised.
    let base = head(&git, dir.path());
    std::fs::write(dir.path().join("clé.pem"), "k\n").unwrap();
    plain_git(dir.path(), &["add", "clé.pem"]);
    plain_git(dir.path(), &["commit", "-qm", "key", "--no-verify"]);
    let named = tamma_git::secret_guard::check_range(&git, dir.path(), Some(&base), "HEAD")
        .unwrap_err()
        .to_string();
    assert!(named.contains("clé.pem"), "named as written, not quoted");
}
