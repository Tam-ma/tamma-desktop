//! Repo-hygiene PR 5: a shell `git commit` / `git push` a person allowed runs only after the
//! same name-only secret check as `tamma_git_commit` / `tamma_git_push`, in real repositories.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use tamma_providers::driver::{ApprovalDecision, ApprovalRequest};
use tamma_providers::shell_git_guard::{check, check_request, steer, Blocked};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.email=dev@example.invalid",
            "-c",
            "user.name=dev",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed with {}",
        args[0],
        out.status
    );
}

struct Repo {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    remote: PathBuf,
}

/// A checkout on `feature` with one pushed commit, and a bare remote whose default is `main`.
fn repo() -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = base.join("wt");
    let remote = base.join("remote.git");
    std::fs::create_dir_all(&dir).unwrap();
    git(&base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "x\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "ignored.env\n").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "base"]);
    git(&dir, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&dir, &["push", "-q", "origin", "main"]);
    git(&dir, &["checkout", "-qb", "feature"]);
    Repo {
        _tmp: tmp,
        dir,
        remote,
    }
}

#[test]
fn an_allowed_shell_commit_with_a_staged_env_file_is_blocked() {
    let r = repo();
    std::fs::write(r.dir.join(".env"), "TOKEN=x\n").unwrap();
    git(&r.dir, &["add", ".env"]);
    for cmd in [
        "git commit -m 'add config'",
        "git commit -qam wip",
        "git -C . commit -m x",
        "git -c user.name=x commit -m x",
        "bash -c 'git commit -m x'",
    ] {
        assert_eq!(
            check(cmd, Some(&r.dir)),
            Err(Blocked::SecretStaged(1)),
            "{cmd}"
        );
    }
    // Unstaging and ignoring it clears the commit.
    git(&r.dir, &["rm", "-q", "--cached", ".env"]);
    std::fs::write(r.dir.join(".gitignore"), "ignored.env\n.env\n").unwrap();
    git(&r.dir, &["add", ".gitignore"]);
    assert_eq!(check("git commit -m 'ignore env'", Some(&r.dir)), Ok(()));
}

#[test]
fn add_all_then_commit_counts_untracked_files_that_are_not_ignored() {
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "1\n").unwrap();
    assert_eq!(check("git add -A && git commit -m x", Some(&r.dir)), Ok(()));
    // An ignored secret file never reaches a commit.
    std::fs::write(r.dir.join("ignored.env"), "TOKEN=x\n").unwrap();
    assert_eq!(check("git add -A && git commit -m x", Some(&r.dir)), Ok(()));
    // One that isn't ignored would be staged by `git add -A` before the commit.
    std::fs::create_dir_all(r.dir.join("config")).unwrap();
    std::fs::write(r.dir.join("config/.env.production"), "TOKEN=x\n").unwrap();
    assert_eq!(
        check("git add -A && git commit -m x", Some(&r.dir)),
        Err(Blocked::SecretStaged(1))
    );
}

#[test]
fn a_push_whose_commits_add_a_secret_file_is_blocked() {
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "1\n").unwrap();
    git(&r.dir, &["add", "app.js"]);
    git(&r.dir, &["commit", "-qm", "app"]);
    for cmd in [
        "git push",
        "git push -u origin feature",
        "git push origin HEAD",
        "git push origin feature:refs/heads/feature",
    ] {
        assert_eq!(check(cmd, Some(&r.dir)), Ok(()), "{cmd}");
    }
    std::fs::write(r.dir.join("id_rsa"), "key\n").unwrap();
    git(&r.dir, &["add", "id_rsa"]);
    git(&r.dir, &["commit", "-qm", "key"]);
    std::fs::remove_file(r.dir.join("id_rsa")).unwrap();
    git(&r.dir, &["commit", "-qam", "remove key"]);
    for cmd in [
        "git push",
        "git push -u origin feature",
        "git push origin HEAD:main",
        "git -C . push origin feature",
    ] {
        assert_eq!(
            check(cmd, Some(&r.dir)),
            Err(Blocked::SecretPushed(1)),
            "{cmd}"
        );
    }
    // Commits the remote already has are not sent again.
    Command::new("git")
        .args(["push", "-q", "origin", "feature"])
        .current_dir(&r.dir)
        .status()
        .unwrap();
    assert!(r.remote.join("refs/heads/feature").exists() || r.remote.join("packed-refs").exists());
    assert_eq!(check("git push origin feature", Some(&r.dir)), Ok(()));
}

#[test]
fn a_checkout_setting_that_names_a_program_stops_the_push_check() {
    let r = repo();
    std::fs::write(r.dir.join("app.js"), "1\n").unwrap();
    git(&r.dir, &["add", "app.js"]);
    git(&r.dir, &["commit", "-qm", "app"]);
    assert_eq!(check("git push", Some(&r.dir)), Ok(()));
    // The check's `ls-remote` runs outside the agent's sandbox, so it never starts a program
    // the checkout's own settings name (here one that would leave a mark if it ran).
    let mark = r.dir.join("ran");
    git(
        &r.dir,
        &[
            "config",
            "core.sshCommand",
            &format!("touch {}", mark.display()),
        ],
    );
    git(
        &r.dir,
        &["remote", "set-url", "origin", "ssh://example.invalid/x.git"],
    );
    assert_eq!(check("git push", Some(&r.dir)), Err(Blocked::CheckFailed));
    assert!(!mark.exists());
    // A commit check asks no remote: it still runs, with filter drivers off.
    git(
        &r.dir,
        &[
            "config",
            "filter.x.clean",
            &format!("touch {}", mark.display()),
        ],
    );
    std::fs::write(r.dir.join(".gitattributes"), "*.js filter=x\n").unwrap();
    std::fs::write(r.dir.join("app.js"), "2\n").unwrap();
    assert_eq!(check("git commit -am x", Some(&r.dir)), Ok(()));
    assert!(!mark.exists());
}

#[test]
fn what_the_check_cannot_read_fails_closed() {
    let r = repo();
    for cmd in [
        "GIT_DIR=.git git commit -m x",
        "env GIT_INDEX_FILE=/tmp/idx git commit -m x",
        "git --git-dir=.git commit -m x",
        "git -c alias.ci=commit ci -m x",
        "git commit-tree HEAD^{tree} -m x",
        "git update-ref refs/heads/feature HEAD",
        "git stash create",
        "git stash -u",
        "git -c core.worktree=../elsewhere commit -m x",
        "git -c push.default=matching push",
        "git commit -m x && git push",
        "git am 0001.patch",
        "npm test && git commit -m x",
        "echo x > .env && git add -A && git commit -m x",
        "git cherry-pick abc && git push",
        "cd \"$D\" && git commit -m x",
        "git push --all",
        "git push --mirror",
        "git push origin 'refs/heads/*:refs/heads/*'",
        "git push https://example.invalid/x.git feature",
        "git send-pack origin feature",
        "git push origin $BRANCH",
        "env HOME=/tmp/other git push",
    ] {
        assert_eq!(check(cmd, Some(&r.dir)), Err(Blocked::Unreadable), "{cmd}");
    }
    // No folder: any commit fails closed; other commands are left alone.
    assert_eq!(check("git commit -m x", None), Err(Blocked::Unreadable));
    assert_eq!(check("ls", None), Ok(()));
    // No remote it can reach: the push check can't run.
    git(
        &r.dir,
        &["remote", "set-url", "origin", "/nonexistent/remote.git"],
    );
    assert_eq!(check("git push", Some(&r.dir)), Err(Blocked::CheckFailed));
    // Not a repository.
    let plain = tempfile::tempdir().unwrap();
    assert_eq!(
        check("git commit -m x", Some(plain.path())),
        Err(Blocked::CheckFailed)
    );
}

#[test]
fn an_alias_from_git_config_is_looked_up() {
    let r = repo();
    // No alias: an add-on program, which this check leaves alone like any other program.
    assert_eq!(check("git frobnicate", Some(&r.dir)), Ok(()));
    git(&r.dir, &["config", "alias.ci", "commit"]);
    assert_eq!(check("git ci -m x", Some(&r.dir)), Err(Blocked::Unreadable));
    assert_eq!(
        check("git config alias.sv commit && git sv -m x", Some(&r.dir)),
        Err(Blocked::Unreadable)
    );
}

#[test]
fn other_commands_are_untouched() {
    let r = repo();
    for cmd in ["ls", "git status", "git diff && git log -1", "npm test"] {
        assert_eq!(check(cmd, Some(&r.dir)), Ok(()), "{cmd}");
    }
}

fn bash(command: &str) -> ApprovalRequest {
    serde_json::from_value(json!({
        "request_id": "1", "tool_name": "Bash", "input": {"command": command},
    }))
    .unwrap()
}

#[test]
fn the_check_reads_git_commands_across_shell_request_shapes() {
    let r = repo();
    std::fs::write(r.dir.join(".env"), "TOKEN=x\n").unwrap();
    git(&r.dir, &["add", ".env"]);
    for (tool, input) in [
        ("terminal", json!({"cmd": "git commit -m x"})),
        (
            "exec_command",
            json!({"command": ["git", "commit", "-m", "x"]}),
        ),
        ("bash", json!({"metadata": {"command": "git commit -m x"}})),
    ] {
        let req = ApprovalRequest {
            tool_name: tool.into(),
            request_id: "1".into(),
            input,
            tool_use_id: None,
            suggestions: None,
        };
        assert_eq!(
            check_request(Some(&r.dir), &req),
            Err(Blocked::SecretStaged(1))
        );
        let ApprovalDecision::Deny { reason } = steer(ApprovalDecision::deny("declined"), &req)
        else {
            panic!("expected refusal");
        };
        assert!(reason.contains("tamma_git_commit"));
    }
}

#[test]
fn a_refusal_names_the_checked_tools() {
    for cmd in ["git commit -m x", "git push", "git -C app commit -m x"] {
        let ApprovalDecision::Deny { reason } = steer(ApprovalDecision::deny("no"), &bash(cmd))
        else {
            panic!("{cmd}");
        };
        assert!(reason.starts_with("no. "));
        assert!(reason.contains("tamma_git_commit"));
        assert!(reason.contains("tamma_git_push"));
    }
    assert_eq!(
        steer(ApprovalDecision::deny("no"), &bash("ls")),
        ApprovalDecision::deny("no")
    );
    assert_eq!(
        steer(ApprovalDecision::AllowOnce, &bash("git commit -m x")),
        ApprovalDecision::AllowOnce
    );
    for b in [
        Blocked::SecretStaged(2),
        Blocked::SecretPushed(1),
        Blocked::Unreadable,
        Blocked::CheckFailed,
    ] {
        let m = b.message();
        assert!(
            m.contains("tamma_git_commit") && m.contains("tamma_git_push"),
            "{m}"
        );
        assert!(!m.contains('/'), "no paths: {m}");
    }
}

#[test]
fn a_request_cwd_outside_the_turn_folder_fails_closed() {
    let r = repo();
    let mut req = bash("git commit -m x");
    req.input["cwd"] = json!("../elsewhere");
    assert_eq!(check_request(Some(&r.dir), &req), Err(Blocked::Unreadable));
    std::fs::write(r.dir.join(".env"), "TOKEN=x\n").unwrap();
    git(&r.dir, &["add", ".env"]);
    assert_eq!(
        check_request(Some(&r.dir), &bash("git commit -m x")),
        Err(Blocked::SecretStaged(1))
    );
}
