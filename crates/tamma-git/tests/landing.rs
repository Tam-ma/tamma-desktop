//! Local landing never writes in the person's own checkout, except for the one fast-forward
//! [`Workspace::land_local_into_root`] allows (#217), tested at the end of this file.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::{
    CheckoutMode, CreateRequest, GitError, Landing, RootBlock, RootUpdate, Workspace,
    WorkspaceConfig,
};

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
        // The helper skips the system config and Tamma's git does not; pin line endings in the
        // repo so both read files the same way (Windows sets `core.autocrlf=true` system-wide).
        git(&repo, &["config", "core.autocrlf", "false"]);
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

// ---- #217: fast-forwarding the project root once the local merge is allowed.

impl Fx {
    /// Undoes the fixture's unsaved edit so the root is clean (its untracked `notes.txt` stays).
    fn clean_root(&self) {
        std::fs::write(self.repo.join("README.md"), "hello\n").unwrap();
        assert_eq!(git(&self.repo, &["status", "--porcelain=v1", "-uno"]), "");
    }

    /// Every byte of the root that a fast-forward could change: the checkout, the index and
    /// `main`.
    fn root_bytes(&self) -> (String, String, String, String, String, Vec<u8>) {
        let (head, status, readme, notes) = self.checkout();
        (
            head,
            status,
            readme,
            notes,
            git(&self.repo, &["rev-parse", "main"]),
            std::fs::read(self.repo.join(".git/index")).unwrap(),
        )
    }
}

#[test]
fn a_clean_root_on_the_target_branch_fast_forwards_and_lands() {
    let fx = Fx::new();
    fx.clean_root();
    let (_, head) = fx.work("w1", "refs/heads/main");

    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::Merged);
    assert_eq!(root, Some(RootUpdate::FastForwarded));
    assert_eq!(
        root.unwrap().to_json(),
        serde_json::json!({"fast_forwarded": true})
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), head);
    assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&fx.repo, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(
        std::fs::read_to_string(fx.repo.join("feature.txt")).unwrap(),
        "w1"
    );
    // The untracked file that was not in the way is left alone.
    assert_eq!(
        std::fs::read_to_string(fx.repo.join("notes.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(git(&fx.repo, &["status", "--porcelain=v1"]), "?? notes.txt");
}

#[test]
fn a_dirty_tracked_file_keeps_the_root_byte_for_byte() {
    let fx = Fx::new();
    let (rec, head) = fx.work("w1", "refs/heads/main");
    let before = fx.root_bytes();

    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(
        root,
        Some(RootUpdate::Blocked(RootBlock::UncommittedChanges))
    );
    assert_eq!(fx.root_bytes(), before, "the root is unchanged");
    assert_eq!(
        git(&fx.repo, &["rev-parse", rec.branch.as_deref().unwrap()]),
        head
    );
    // The event payload carries the reason, never file names.
    let event = root.unwrap().to_json();
    assert_eq!(event["fast_forwarded"], false);
    assert_eq!(event["blocked_by"], "uncommitted_changes");
    assert_eq!(
        event["reason"],
        "the project folder has uncommitted changes"
    );
    assert!(!event.to_string().contains("README"));

    // A staged-only change blocks too.
    git(&fx.repo, &["add", "README.md"]);
    let before = fx.root_bytes();
    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(
        root,
        Some(RootUpdate::Blocked(RootBlock::UncommittedChanges))
    );
    assert_eq!(fx.root_bytes(), before);
}

#[test]
fn a_root_branch_that_moved_on_is_not_a_fast_forward() {
    let fx = Fx::new();
    let (_, head) = fx.work("w1", "refs/heads/main");
    // The person commits on `main` after the work started: the work no longer fast-forwards.
    git(&fx.repo, &["commit", "-q", "--no-verify", "-am", "mine"]);
    let before = fx.root_bytes();

    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(root, Some(RootUpdate::Blocked(RootBlock::NotFastForward)));
    assert_eq!(fx.root_bytes(), before);
}

#[test]
fn an_untracked_file_in_the_way_stops_and_is_left_alone() {
    let fx = Fx::new();
    fx.clean_root();
    let (_, head) = fx.work("w1", "refs/heads/main");
    // The work adds `feature.txt`; the person has an untracked file at the same path.
    std::fs::write(fx.repo.join("feature.txt"), "the person's own file\n").unwrap();
    let before = fx.root_bytes();

    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(
        root,
        Some(RootUpdate::Blocked(RootBlock::UntrackedInTheWay))
    );
    assert_eq!(fx.root_bytes(), before);
    assert_eq!(
        std::fs::read_to_string(fx.repo.join("feature.txt")).unwrap(),
        "the person's own file\n"
    );
}

#[test]
fn without_an_allowed_merge_a_clean_root_still_waits() {
    let fx = Fx::new();
    fx.clean_root();
    let (_, head) = fx.work("w1", "refs/heads/main");
    let before = fx.root_bytes();

    // `land_local` is what landing uses when the merge was not allowed: unchanged from #199.
    let landing = fx.ws.land_local(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(fx.root_bytes(), before);
}

#[test]
fn a_root_paused_mid_rebase_on_the_branch_stops() {
    let fx = Fx::new();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "wip"]);
    let (_, head) = fx.work("w1", "refs/heads/main");
    // Detached HEAD: a rebase of `main` paused after its first step.
    git_stops(&fx.repo, &["rebase", "-q", "--exec", "false", "HEAD~1"]);
    let before = fx.root_bytes();

    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(root, Some(RootUpdate::Blocked(RootBlock::NotOnBranch)));
    assert_eq!(fx.root_bytes(), before);
}

#[test]
fn a_root_on_another_branch_or_detached_is_never_written() {
    for detach in [false, true] {
        let fx = Fx::new();
        fx.clean_root();
        let (_, head) = fx.work("w1", "refs/heads/main");
        if detach {
            git(&fx.repo, &["checkout", "-q", "--detach", "main"]);
        } else {
            git(&fx.repo, &["checkout", "-q", "release"]);
        }
        let root_head = git(&fx.repo, &["rev-parse", "HEAD"]);

        // Nothing has `main` checked out, so only its ref moves (as in #199); the root's HEAD
        // and files stay as they were.
        let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
        assert_eq!(landing, Landing::Merged);
        assert_eq!(root, None, "the root was not considered");
        assert_eq!(git(&fx.repo, &["rev-parse", "main"]), head);
        assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), root_head);
        assert!(!fx.repo.join("feature.txt").exists());
    }
}

#[test]
fn a_root_on_another_branch_while_a_worktree_holds_the_target_stops() {
    let fx = Fx::new();
    fx.clean_root();
    let (_, head) = fx.work("w1", "refs/heads/main");
    // The person moves the root to `release` and checks `main` out in a worktree of their own.
    git(&fx.repo, &["checkout", "-q", "release"]);
    let other = fx.repo.parent().unwrap().join("other");
    git(
        &fx.repo,
        &["worktree", "add", "-q", other.to_str().unwrap(), "main"],
    );
    let main = git(&fx.repo, &["rev-parse", "main"]);
    let before = fx.root_bytes();

    let (landing, root) = fx.ws.land_local_into_root(&fx.repo, "main", &head).unwrap();
    assert_eq!(landing, Landing::ReadyToMerge);
    assert_eq!(
        root,
        Some(RootUpdate::Blocked(RootBlock::CheckedOutElsewhere))
    );
    assert_eq!(fx.root_bytes(), before);
    assert_eq!(git(&other, &["rev-parse", "HEAD"]), main);
}
