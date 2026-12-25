//! Tamma's own commits, merges and pushes go through the staged-secret guard (PR 4): a secret
//! file stops the site with `blocked-secret`, nothing is committed or merged, and what the
//! site reports carries counts and closed codes only.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_core::spawn_retry::write_executable;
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
    assert!(out.status.success(), "git fixture command failed");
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
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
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
        panic!("expected blocked-secret error");
    };
    assert_eq!(b.step_id, step);
    assert!(b.counts.secret >= 1);
    assert_eq!(err.stable_code(), Some("REPO.BLOCKED_SECRET"));
    let data = err.data().unwrap();
    assert_eq!(data["outcome"], "blocked-secret");
    assert_eq!(data["step_id"], step);
    let shown = format!("{err} {data}");
    assert!(!shown.contains("canary"), "blocked-secret leaked canary");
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
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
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
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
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
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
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
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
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

    let err = fx
        .ws
        .sync_branch(&rec.worktree_id, tamma_git::LandsOn::LocalBranch)
        .unwrap_err();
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
    let pins = git(wt, &["for-each-ref", "refs/tamma/cp/"]);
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
    assert_eq!(git(wt, &["for-each-ref", "refs/tamma/cp/"]), pins);
}

/// Hooks in the repository's shared hooks folder that leave a mark when any of them runs.
fn plant_hooks(fx: &Fx) -> PathBuf {
    let marker = fx.root.join("hook-ran");
    let hooks = fx.repo.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for name in [
        "pre-commit",
        "prepare-commit-msg",
        "commit-msg",
        "post-commit",
        "pre-merge-commit",
        "post-merge",
        "post-checkout",
        "reference-transaction",
    ] {
        write_executable(
            &hooks.join(name),
            format!("#!/bin/sh\necho {name} >> '{}'\n", marker.display()),
        )
        .unwrap();
    }
    marker
}

/// A managed parent checkout and a child forked from its branch.
fn parent_and_child(fx: &Fx) -> (tamma_git::WorktreeRecord, tamma_git::WorktreeRecord) {
    let parent = fx.child("parent");
    let child = fx
        .ws
        .create(&CreateRequest {
            repo_path: fx.repo.clone(),
            workflow_id: "child-of-parent".into(),
            base_ref: parent.branch.clone().unwrap(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    (parent, child)
}

#[test]
fn a_managed_parent_merge_back_runs_no_hook() {
    let fx = Fx::new();
    let (parent, child) = parent_and_child(&fx);
    // The parent moved on, so the merge makes a merge commit (`pre-merge-commit` would run).
    std::fs::write(parent.worktree_path.join("parent.txt"), "p\n").unwrap();
    git(&parent.worktree_path, &["add", "-A"]);
    git(
        &parent.worktree_path,
        &["commit", "-q", "--no-verify", "-m", "parent"],
    );
    // Uncommitted work in the child, so `merge_back` commits it first.
    std::fs::write(child.worktree_path.join("app.rs"), "fn main() {}\n").unwrap();
    let marker = plant_hooks(&fx);

    let out = fx
        .ws
        .merge_back(&child.worktree_id, &parent.worktree_path, None)
        .unwrap();
    assert!(
        !marker.exists(),
        "a hook ran: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
    let merged = git(&parent.worktree_path, &["rev-parse", "HEAD"]);
    git(
        &parent.worktree_path,
        &["merge-base", "--is-ancestor", &out.commit, &merged],
    );
    git(
        &parent.worktree_path,
        &["cat-file", "-e", &format!("{merged}:app.rs")],
    );
}

#[test]
fn a_secret_the_child_committed_stops_a_clean_merge_back_before_anything_is_committed() {
    let fx = Fx::new();
    let rec = fx.child("prior");
    let wt = &rec.worktree_path;
    std::fs::write(wt.join(".env"), "TOKEN=canary-value\n").unwrap();
    git(wt, &["add", "-A"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "agent"]);
    let head = git(wt, &["rev-parse", "HEAD"]);
    let main = git(&fx.repo, &["rev-parse", "main"]);
    // Clean edits on top: on their own they would pass.
    std::fs::write(wt.join("app.rs"), "fn main() {}\n").unwrap();

    let err = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head, "nothing committed");
    assert_eq!(
        git(&fx.repo, &["rev-parse", "main"]),
        main,
        "nothing merged"
    );
    assert_eq!(git(wt, &["diff", "--cached", "--name-only"]), "");
    assert!(wt.join("app.rs").exists(), "the edits stay");
}

#[test]
fn a_managed_parent_merge_back_never_merges_a_committed_secret() {
    let fx = Fx::new();
    let (parent, child) = parent_and_child(&fx);
    let wt = &child.worktree_path;
    std::fs::write(wt.join(".env"), "TOKEN=canary-value\n").unwrap();
    git(wt, &["add", "-A"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "add"]);
    git(wt, &["rm", "-q", "--", ".env"]);
    git(wt, &["commit", "-q", "--no-verify", "-m", "remove"]);
    let before = git(&parent.worktree_path, &["rev-parse", "HEAD"]);

    let err = fx
        .ws
        .merge_back(&child.worktree_id, &parent.worktree_path, None)
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(&parent.worktree_path, &["rev-parse", "HEAD"]), before);
}

/// A branch whose first commit adds a secret file and whose second deletes it again.
fn commit_then_delete(dir: &Path, branch: &str, secret: &str) -> String {
    git(dir, &["checkout", "-q", "-b", branch]);
    std::fs::write(dir.join(secret), "TOKEN=canary-value\n").unwrap();
    std::fs::write(dir.join("ok.txt"), "ok\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--no-verify", "-m", "add"]);
    git(dir, &["rm", "-q", "--", secret]);
    git(dir, &["commit", "-q", "--no-verify", "-m", "remove"]);
    let tip = git(dir, &["rev-parse", "HEAD"]);
    git(dir, &["checkout", "-q", "main"]);
    tip
}

#[test]
fn a_local_landing_never_moves_a_branch_over_a_secret() {
    let fx = Fx::new();
    git(&fx.repo, &["branch", "release"]);
    let tip = commit_then_delete(&fx.repo, "feature", ".env");
    let release = git(&fx.repo, &["rev-parse", "release"]);
    let main = git(&fx.repo, &["rev-parse", "main"]);

    // `release` is checked out nowhere: the ref would move with `update-ref`.
    let err = fx
        .ws
        .land_local(&fx.repo, "refs/heads/release", &tip)
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(&fx.repo, &["rev-parse", "release"]), release);

    // `main` is the root's branch: the root would fast-forward.
    let err = fx
        .ws
        .land_local(&fx.repo, "refs/heads/main", &tip)
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    let err = fx
        .ws
        .land_local_into_root(&fx.repo, "refs/heads/main", &tip)
        .unwrap_err();
    assert_blocked(&err, "hygiene-check");
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
    assert!(!fx.repo.join("ok.txt").exists(), "the root is untouched");
}

#[test]
fn a_ref_only_landing_skips_reference_transaction_hooks() {
    let fx = Fx::new();
    git(&fx.repo, &["branch", "release"]);
    git(
        &fx.repo,
        &["commit", "-q", "--allow-empty", "-m", "advance"],
    );
    let tip = git(&fx.repo, &["rev-parse", "HEAD"]);
    let marker = plant_hooks(&fx);

    assert_eq!(
        fx.ws.land_local(&fx.repo, "release", &tip).unwrap(),
        tamma_git::Landing::Merged
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "release"]), tip);
    assert!(!marker.exists());
}

#[test]
fn checkpoint_pins_and_materialization_skip_reference_transaction_hooks() {
    let fx = Fx::new();
    let rec = fx.child("checkpoint");
    let wt = &rec.worktree_path;
    git(
        &fx.repo,
        &["commit", "-q", "--allow-empty", "-m", "advance"],
    );
    let marker = plant_hooks(&fx);

    let cp = fx
        .ws
        .checkpoint_begin(&rec.worktree_id, "run", "turn")
        .unwrap();
    fx.ws
        .integrate(&cp.checkpoint_id, "refs/heads/main", IntegrationMode::Merge)
        .unwrap();
    let cp = fx.ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    let snap = cp.after.as_ref().unwrap();
    let candidate = git(
        wt,
        &[
            "commit-tree",
            &snap.tree,
            "-p",
            snap.head.as_deref().unwrap(),
            "-m",
            "reviewed",
        ],
    );
    fx.ws.pin_reviewed(&cp, &candidate).unwrap();
    fx.ws
        .materialize_commit(&rec.worktree_id, &candidate, &snap.tree)
        .unwrap();

    assert_eq!(git(wt, &["rev-parse", "HEAD"]), candidate);
    assert!(!marker.exists());
}

#[test]
fn an_integration_never_brings_in_a_secret_committed_and_deleted_again() {
    let fx = Fx::new();
    let rec = fx.child("integrate-history");
    let wt = &rec.worktree_path;
    let head = git(wt, &["rev-parse", "HEAD"]);
    commit_then_delete(&fx.repo, "incoming", "id_ed25519");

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
    assert!(!wt.join("ok.txt").exists());
}

#[test]
fn from_nothing_every_commit_counts_and_a_merge_is_compared_with_the_empty_tree() {
    use tamma_git::hygiene::{committed, guard, range_changes, Guarded};
    let fx = Fx::new();
    let g = tamma_git::Git::system().unwrap();
    // A branch with no shared history: its first commit adds the secret, the second deletes it.
    git(&fx.repo, &["checkout", "-q", "--orphan", "fresh"]);
    git(&fx.repo, &["rm", "-q", "-r", "--cached", "--", "."]);
    std::fs::write(fx.repo.join(".env"), "TOKEN=canary-value\n").unwrap();
    git(&fx.repo, &["add", "--", ".env"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "first"]);
    git(&fx.repo, &["rm", "-q", "--", ".env"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "second"]);
    let fresh = git(&fx.repo, &["rev-parse", "HEAD"]);
    let set = range_changes(&g, &fx.repo, None, &fresh).unwrap();
    assert_blocked(&guard(&set, Guarded::Commit).unwrap_err(), "hygiene-check");

    // A merge commit whose tree holds a secret: against nothing, the secret is in it.
    git(&fx.repo, &["checkout", "-q", "-f", "main"]);
    git(&fx.repo, &["checkout", "-q", "-b", "side"]);
    std::fs::write(fx.repo.join(".env"), "TOKEN=canary-value\n").unwrap();
    git(&fx.repo, &["add", "--", ".env"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "side"]);
    git(&fx.repo, &["checkout", "-q", "main"]);
    std::fs::write(fx.repo.join("main.txt"), "m\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "main"]);
    git(
        &fx.repo,
        &["merge", "-q", "--no-ff", "--no-edit", "--no-verify", "side"],
    );
    let merge = git(&fx.repo, &["rev-parse", "HEAD"]);
    let set = committed(&g, &fx.repo, None, &merge).unwrap();
    assert!(set.entries.iter().any(|e| e.path == ".env"), "{set:?}");
    assert_blocked(&guard(&set, Guarded::Commit).unwrap_err(), "hygiene-check");
}

#[test]
fn a_filter_planted_after_the_fork_stops_merge_back_and_sync() {
    let fx = Fx::new();
    let rec = fx.child("filter");
    let wt = &rec.worktree_path;
    let cp = fx
        .ws
        .checkpoint_begin(&rec.worktree_id, "run", "turn")
        .unwrap();
    let snap = &cp.before;
    let marker = fx.root.join("filter-ran");
    std::fs::write(wt.join(".gitattributes"), "*.rs filter=evil\n").unwrap();
    std::fs::write(wt.join("app.rs"), "fn main() {}\n").unwrap();
    git(
        wt,
        &[
            "config",
            "filter.evil.clean",
            &format!("sh -c 'touch {}; cat'", marker.display()),
        ],
    );
    let head = git(wt, &["rev-parse", "HEAD"]);
    let main = git(&fx.repo, &["rev-parse", "main"]);

    let err = fx
        .ws
        .merge_back(&rec.worktree_id, &fx.repo, Some("refs/heads/main"))
        .unwrap_err();
    assert!(
        !matches!(err, GitError::SecretBlocked(_)),
        "expected repo-guard error, not SecretBlocked"
    );
    assert_eq!(git(wt, &["rev-parse", "HEAD"]), head, "nothing committed");
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]), main);
    assert!(fx
        .ws
        .sync_branch(&rec.worktree_id, tamma_git::LandsOn::LocalBranch)
        .is_err());
    assert!(fx.ws.snapshot(wt).is_err());
    assert!(fx
        .ws
        .integrate(&cp.checkpoint_id, "refs/heads/main", IntegrationMode::Merge)
        .is_err());
    assert!(fx.ws.checkpoint_end(&cp.checkpoint_id).is_err());
    assert!(fx.ws.pin_reviewed(&cp, &head).is_err());
    assert!(fx
        .ws
        .materialize_commit(&rec.worktree_id, &snap.commit, &snap.tree)
        .is_err());
    assert_eq!(
        fx.ws.checkpoint(&cp.checkpoint_id).unwrap().pin_refs(),
        cp.pin_refs()
    );
    assert!(!marker.exists(), "the filter ran");
}
