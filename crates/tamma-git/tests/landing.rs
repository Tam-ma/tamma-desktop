//! Local landing never writes in the person's own checkout.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::{CheckoutMode, CreateRequest, GitError, Landing, Workspace, WorkspaceConfig};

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

struct Fx {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    ws: Workspace,
}

impl Fx {
    /// A repository on `main` with a local edit and an untracked file in its checkout.
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        git(&repo, &["branch", "release"]);
        std::fs::write(repo.join("README.md"), "my unsaved edit\n").unwrap();
        std::fs::write(repo.join("notes.txt"), "mine\n").unwrap();
        let ws = Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap();
        Fx {
            _tmp: tmp,
            repo,
            ws,
        }
    }

    /// A managed worktree from `base` with one committed change.
    fn work(&self, wf: &str, base: &str) -> (tamma_git::WorktreeRecord, String) {
        let rec = self
            .ws
            .create(&CreateRequest {
                repo_path: self.repo.clone(),
                workflow_id: wf.into(),
                base_ref: base.into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        let wt = &rec.worktree_path;
        std::fs::write(wt.join("feature.txt"), wf).unwrap();
        git(wt, &["add", "-A"]);
        git(wt, &["commit", "-q", "--no-verify", "-m", "feature"]);
        let head = git(wt, &["rev-parse", "HEAD"]);
        (rec, head)
    }

    /// The checkout as the person sees it: HEAD, status and file contents.
    fn checkout(&self) -> (String, String, String, String) {
        (
            git(&self.repo, &["rev-parse", "HEAD"]),
            git(&self.repo, &["status", "--porcelain=v1"]),
            std::fs::read_to_string(self.repo.join("README.md")).unwrap(),
            std::fs::read_to_string(self.repo.join("notes.txt")).unwrap(),
        )
    }
}

#[test]
fn landing_a_base_nothing_has_checked_out_moves_the_ref_only() {
    let fx = Fx::new();
    let before = fx.checkout();
    let (_, head) = fx.work("w1", "refs/heads/release");

    let landing = fx.ws.land_local(&fx.repo, "release", &head).unwrap();
    assert_eq!(landing, Landing::Merged);
    assert_eq!(git(&fx.repo, &["rev-parse", "release"]), head);
    assert_eq!(fx.checkout(), before, "the person's checkout is untouched");
    assert!(!fx.repo.join("feature.txt").exists());

    // Fast-forward only: a base that moved on is refused and left alone.
    let (_, other) = fx.work("w2", "refs/heads/main");
    let err = fx.ws.land_local(&fx.repo, "release", &other).unwrap_err();
    assert!(matches!(err, GitError::Conflict(_)), "{err}");
    assert_eq!(git(&fx.repo, &["rev-parse", "release"]), head);
}

#[test]
fn landing_on_the_checked_out_base_is_ready_to_merge() {
    let fx = Fx::new();
    let before = fx.checkout();
    let main = git(&fx.repo, &["rev-parse", "main"]);
    let (rec, head) = fx.work("w1", "refs/heads/main");

    let landing = fx
        .ws
        .land_local(&fx.repo, "refs/heads/main", &head)
        .unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
    assert_eq!(fx.checkout(), before, "the person's checkout is untouched");
    assert_eq!(
        git(&fx.repo, &["rev-parse", rec.branch.as_deref().unwrap()]),
        head
    );
    assert_eq!(
        tamma_git::ready_to_merge_message(rec.branch.as_deref().unwrap(), "refs/heads/main"),
        "Your work is on branch tamma/w1. Merge it into main when ready: git merge tamma/w1"
    );
}

#[test]
fn merge_back_into_the_root_leaves_it_untouched() {
    let fx = Fx::new();
    let before = fx.checkout();
    let main = git(&fx.repo, &["rev-parse", "main"]);
    let rec = fx
        .ws
        .create(&CreateRequest {
            repo_path: fx.repo.clone(),
            workflow_id: "child".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    std::fs::write(rec.worktree_path.join("child.txt"), "from child\n").unwrap();

    // The root has uncommitted edits; that no longer blocks anything because it is not written.
    let out = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
        .unwrap();
    assert_eq!(out.landing, Landing::ReadyToMerge);
    assert_eq!(
        out.message.as_deref(),
        Some("Your work is on branch tamma/child. Merge it into main when ready: git merge tamma/child")
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
    assert_eq!(fx.checkout(), before, "the person's checkout is untouched");
    assert!(!fx.repo.join("child.txt").exists());
    assert_eq!(git(&fx.repo, &["rev-parse", "tamma/child"]), out.commit);
    git(&fx.repo, &["cat-file", "-e", "tamma/child:child.txt"]);

    // The fork guard still holds.
    let err = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/release"))
        .unwrap_err();
    assert!(err.to_string().contains("changed since the fork"), "{err}");
}

/// Runs git expecting it to stop (non-zero), as a paused rebase does.
fn git_stops(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(!out.status.success(), "git {args:?} was expected to stop");
}

#[test]
fn a_base_paused_mid_rebase_is_still_checked_out() {
    let fx = Fx::new();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "wip"]);
    // Pause a rebase of `main` after its first step: HEAD is detached until it ends.
    git_stops(&fx.repo, &["rebase", "-q", "--exec", "false", "HEAD~1"]);
    assert_eq!(
        git(&fx.repo, &["status", "--porcelain=v1", "--branch"])
            .lines()
            .next(),
        Some("## HEAD (no branch)")
    );
    let main = git(&fx.repo, &["rev-parse", "main"]);
    let (_, head) = fx.work("w1", "refs/heads/main");

    let landing = fx.ws.land_local(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
    git(&fx.repo, &["rebase", "--abort"]);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
}

#[test]
fn a_base_paused_mid_bisect_is_still_checked_out() {
    let fx = Fx::new();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "wip"]);
    git(&fx.repo, &["bisect", "start"]);
    git(&fx.repo, &["checkout", "-q", "--detach", "HEAD~1"]);
    let main = git(&fx.repo, &["rev-parse", "main"]);
    let (_, head) = fx.work("w1", "refs/heads/main");

    let landing = fx.ws.land_local(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
}
