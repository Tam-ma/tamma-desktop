//! Tamma's own commits, merges and pushes go through the staged-secret guard (PR 4): a secret
//! file stops the site with `blocked-secret`, nothing is committed or merged, and what the
//! site reports carries counts and closed codes only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::{
    CheckoutMode, CreateRequest, GitError, IntegrationMode, Workspace, WorkspaceConfig,
};

const SECRET: &str = "canary-secret.env";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A secret file nobody may read: the guard works by name and never opens it.
fn write_unreadable(path: &Path) {
    std::fs::write(path, "TOKEN=canary-value\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
}

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    ws: Workspace,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        let ws = Workspace::open(WorkspaceConfig::new(root.join("worktrees"))).unwrap();
        Fx {
            _tmp: tmp,
            root,
            repo,
            ws,
        }
    }

    fn child(&self, id: &str) -> tamma_git::WorktreeRecord {
        self.ws
            .create(&CreateRequest {
                repo_path: self.repo.clone(),
                workflow_id: id.into(),
                base_ref: "refs/heads/main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap()
    }
}

/// The error is the guard's, with its counts, and says nothing about which file.
fn assert_blocked(err: &GitError, step: &str) {
    let GitError::SecretBlocked(b) = err else {
        panic!("expected blocked-secret, got {err}");
    };
    assert_eq!(b.step_id, step);
    assert!(b.counts.secret >= 1);
    assert_eq!(err.stable_code(), Some("REPO.BLOCKED_SECRET"));
    let data = err.data().unwrap();
    assert_eq!(data["outcome"], "blocked-secret");
    assert_eq!(data["step_id"], step);
    let shown = format!("{err} {data}");
    assert!(!shown.contains("canary"), "{shown}");
}

#[test]
fn merge_back_never_commits_an_untracked_secret() {
    let fx = Fx::new();
    let rec = fx.child("child");
    let wt = &rec.worktree_path;
    let head = git(wt, &["rev-parse", "HEAD"]);
    let main = git(&fx.repo, &["rev-parse", "main"]);
    std::fs::write(wt.join("app.rs"), "fn main() {}\n").unwrap();
    write_unreadable(&wt.join(SECRET));

    let err = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"), false)
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head, "nothing committed");
    assert_eq!(
        git(&fx.repo, &["rev-parse", "main"]),
        main,
        "nothing merged"
    );
    assert_eq!(
        git(wt, &["diff", "--cached", "--name-only"]),
        "",
        "nothing staged"
    );
}

#[test]
fn merge_back_never_commits_a_staged_secret() {
    let fx = Fx::new();
    let rec = fx.child("staged");
    let wt = &rec.worktree_path;
    let head = git(wt, &["rev-parse", "HEAD"]);
    std::fs::write(wt.join(".env"), "TOKEN=canary-value\n").unwrap();
    git(wt, &["add", "--", ".env"]);

    let err = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"), false)
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head, "nothing committed");
}

#[test]
fn merge_back_never_lands_a_secret_the_agent_committed_and_deleted() {
    let fx = Fx::new();
    let rec = fx.child("history");
    let wt = &rec.worktree_path;
    let main = git(&fx.repo, &["rev-parse", "main"]);
    std::fs::write(wt.join(".env"), "TOKEN=canary-value\n").unwrap();
    git(wt, &["add", "-A"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "add"]);
    git(wt, &["rm", "-q", "--", ".env"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "remove"]);

    let err = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"), false)
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(
        git(&fx.repo, &["rev-parse", "main"]),
        main,
        "nothing merged"
    );
}

#[test]
fn a_clean_merge_back_still_commits_and_removing_a_secret_is_fine() {
    let fx = Fx::new();
    // The project tracks a secret file; removing it is the fix, never a finding.
    std::fs::write(fx.repo.join(".env"), "TOKEN=old\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "tracked"]);
    let rec = fx.child("clean");
    let wt = &rec.worktree_path;
    std::fs::remove_file(wt.join(".env")).unwrap();
    std::fs::write(wt.join("app.rs"), "fn main() {}\n").unwrap();

    let out = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"), false)
        .unwrap();
    git(
        &fx.repo,
        &["cat-file", "-e", &format!("{}:app.rs", out.commit)],
    );
}

/// A bare origin whose `main` gains a commit adding a secret file after the worktree forked.
fn origin_with_secret(fx: &Fx) -> PathBuf {
    let bare = fx.root.join("origin.git");
    git(
        &fx.root,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    git(
        &fx.repo,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git(&fx.repo, &["push", "-q", "-u", "origin", "main"]);
    bare
}

fn push_secret_to(fx: &Fx, bare: &Path) {
    let pusher = fx.root.join("pusher");
    git(
        &fx.root,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            pusher.to_str().unwrap(),
        ],
    );
    std::fs::write(pusher.join(".env.production"), "TOKEN=canary-value\n").unwrap();
    std::fs::write(pusher.join("other.txt"), "x\n").unwrap();
    git(&pusher, &["add", "-A"]);
    git(&pusher, &["commit", "-q", "--no-verify", "-m", "upstream"]);
    git(&pusher, &["push", "-q", "origin", "main"]);
}

#[test]
fn sync_branch_never_merges_a_secret_from_the_base() {
    let fx = Fx::new();
    let bare = origin_with_secret(&fx);
    let rec = fx.child("sync");
    let wt = &rec.worktree_path;
    std::fs::write(wt.join("app.rs"), "fn main() {}\n").unwrap();
    git(wt, &["add", "-A"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "work"]);
    let head = git(wt, &["rev-parse", "HEAD"]);
    push_secret_to(&fx, &bare);

    let err = fx.ws.sync_branch(&rec.worktree_id).unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head, "nothing merged");
    assert!(!wt.join(".env.production").exists());
}

#[test]
fn an_integration_never_brings_in_a_secret() {
    let fx = Fx::new();
    let rec = fx.child("integrate");
    let wt = &rec.worktree_path;
    let head = git(wt, &["rev-parse", "HEAD"]);
    git(&fx.repo, &["checkout", "-q", "-b", "incoming"]);
    std::fs::write(fx.repo.join("id_rsa"), "canary\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "key"]);
    git(&fx.repo, &["checkout", "-q", "main"]);

    let cp = fx
        .ws
        .checkpoint_begin(&rec.worktree_id, "integrate", "turn-1")
        .unwrap();
    let err = fx
        .ws
        .integrate(
            &cp.checkpoint_id,
            "refs/heads/incoming",
            IntegrationMode::Merge,
        )
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head, "nothing merged");
    assert!(!wt.join("id_rsa").exists());
}
