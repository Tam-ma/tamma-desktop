#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::{
    BaseUnread, BranchSyncOutcome, CheckoutMode, CreateRequest, LandsOn, RemoveOptions, Workspace,
    WorkspaceConfig,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo_with_origin(root: &Path) -> (PathBuf, PathBuf) {
    let bare = root.join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);

    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["config", "user.name", "Test User"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("shared.txt"), "initial\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "initial"]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&repo, &["push", "-u", "origin", "main"]);
    (repo, bare)
}

fn push_commit_to_origin(root: &Path, bare: &Path, file: &str, content: &str, message: &str) {
    let pusher = root.join(format!("pusher-{}", uuid::Uuid::now_v7()));
    git(
        root,
        &[
            "clone",
            "-b",
            "main",
            bare.to_str().unwrap(),
            pusher.to_str().unwrap(),
        ],
    );
    git(&pusher, &["config", "user.name", "Upstream User"]);
    git(&pusher, &["config", "user.email", "upstream@example.com"]);
    std::fs::write(pusher.join(file), content).unwrap();
    git(&pusher, &["add", file]);
    git(&pusher, &["commit", "-m", message]);
    git(&pusher, &["push", "origin", "main"]);
}

#[test]
fn sync_branch_fetches_remote_and_reports_changed_true_then_false() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());
    let root_head_before = git(&repo, &["rev-parse", "HEAD"]);

    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-sync-moved".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    // Commit a feature change in the managed worktree.
    std::fs::write(rec.worktree_path.join("feature.txt"), "from branch\n").unwrap();
    git(&rec.worktree_path, &["add", "feature.txt"]);
    git(&rec.worktree_path, &["commit", "-m", "feature commit"]);
    let branch_head = git(&rec.worktree_path, &["rev-parse", "HEAD"]);

    // Advance origin/main without touching the user's root checkout.
    push_commit_to_origin(tmp.path(), &bare, "base.txt", "from base\n", "base update");

    let first = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    match first {
        BranchSyncOutcome::Synced {
            changed,
            head_before,
            head_after,
            ..
        } => {
            assert!(changed, "head moved so changed must be true");
            assert_eq!(head_before, branch_head);
            assert_ne!(head_before, head_after);
            assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), head_after);
        }
        other => panic!("expected Synced, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(rec.worktree_path.join("feature.txt")).unwrap(),
        "from branch\n"
    );
    assert_eq!(
        std::fs::read_to_string(rec.worktree_path.join("base.txt")).unwrap(),
        "from base\n"
    );
    // User's root checkout was never modified.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), root_head_before);
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");

    // Syncing again with no further base changes reports changed: false.
    let second = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    match second {
        BranchSyncOutcome::Synced {
            changed,
            head_before,
            head_after,
            ..
        } => {
            assert!(!changed, "already up to date so changed must be false");
            assert_eq!(head_before, head_after);
        }
        other => panic!("expected Synced, got {other:?}"),
    }
}

#[test]
fn sync_branch_already_up_to_date_reports_changed_false() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _bare) = init_repo_with_origin(tmp.path());

    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo,
            workflow_id: "wf-sync-uptodate".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    std::fs::write(rec.worktree_path.join("feature.txt"), "feature\n").unwrap();
    git(&rec.worktree_path, &["add", "feature.txt"]);
    git(&rec.worktree_path, &["commit", "-m", "feature commit"]);
    let head = git(&rec.worktree_path, &["rev-parse", "HEAD"]);

    let outcome = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    match outcome {
        BranchSyncOutcome::Synced {
            changed,
            head_before,
            head_after,
            ..
        } => {
            assert!(!changed);
            assert_eq!(head_before, head);
            assert_eq!(head_after, head);
        }
        other => panic!("expected Synced, got {other:?}"),
    }
}

#[test]
fn sync_branch_conflict_aborts_merge_and_leaves_worktree_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());

    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo,
            workflow_id: "wf-sync-conflict".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    // Edit shared.txt on the worktree branch.
    std::fs::write(rec.worktree_path.join("shared.txt"), "branch line\n").unwrap();
    git(&rec.worktree_path, &["add", "shared.txt"]);
    git(&rec.worktree_path, &["commit", "-m", "branch edit"]);
    let branch_head = git(&rec.worktree_path, &["rev-parse", "HEAD"]);

    // Push a conflicting edit to shared.txt on origin/main.
    push_commit_to_origin(
        tmp.path(),
        &bare,
        "shared.txt",
        "base line\n",
        "conflicting base edit",
    );

    let outcome = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert_eq!(
        outcome,
        BranchSyncOutcome::Conflict {
            head: branch_head.clone()
        }
    );

    // HEAD did not move, merge was aborted, and the worktree is completely clean.
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), branch_head);
    assert_eq!(git(&rec.worktree_path, &["status", "--porcelain"]), "");
    assert_eq!(git(&rec.worktree_path, &["ls-files", "--unmerged"]), "");
    let merge_head = Command::new("git")
        .current_dir(&rec.worktree_path)
        .args(["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])
        .status()
        .unwrap();
    assert!(
        !merge_head.success(),
        "MERGE_HEAD must not remain after abort"
    );
    let content = std::fs::read_to_string(rec.worktree_path.join("shared.txt")).unwrap();
    assert_eq!(content, "branch line\n");
    assert!(!content.contains("<<<<<<<"));
}

/// The base a run's own changes are measured against moves only with a sync Tamma ran, survives
/// a restart, and never follows what an agent does to `HEAD`.
#[test]
fn the_effective_base_is_the_recorded_sync_never_head() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());
    let config = || WorkspaceConfig::new(tmp.path().join("worktrees"));
    let ws = Workspace::open(config()).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo,
            workflow_id: "wf-effective-base".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let wt = rec.worktree_path.clone();
    let base = |ws: &Workspace| {
        ws.effective_base(&ws.get(&rec.worktree_id).unwrap())
            .unwrap()
    };
    let started = rec.resolved_base_oid.clone();
    assert_eq!(base(&ws), started);

    std::fs::write(wt.join("feature.txt"), "from branch\n").unwrap();
    git(&wt, &["add", "feature.txt"]);
    git(&wt, &["commit", "-m", "feature commit"]);
    let own = git(&wt, &["rev-parse", "HEAD"]);
    assert_eq!(base(&ws), started, "the run's own commit is no base");

    push_commit_to_origin(tmp.path(), &bare, "base.txt", "from base\n", "base update");
    let BranchSyncOutcome::Synced { base_oid, .. } = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap()
    else {
        panic!("expected Synced");
    };
    assert_eq!(base(&ws), base_oid);
    drop(ws);
    let ws = Workspace::open(config()).unwrap();
    assert_eq!(base(&ws), base_oid, "the synced base survives a restart");

    // Back to before the sync: the branch no longer holds what it brought in.
    git(&wt, &["reset", "--hard", &own]);
    assert_eq!(base(&ws), started);
}

/// A protected git setting that changed after the worktree was made (husky's first install), or
/// grafts, refuse the guarded git and not the base. Another git folder refuses both.
#[test]
fn the_effective_base_is_read_when_the_guarded_git_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _bare) = init_repo_with_origin(tmp.path());
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-base-unguarded".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    assert!(ws.comparison_git(&rec).unwrap().1);

    git(&repo, &["config", "core.hooksPath", ".husky/_"]);
    assert!(ws.guarded_git(&rec).is_err());
    assert!(!ws.comparison_git(&rec).unwrap().1);
    assert_eq!(ws.effective_base(&rec).unwrap(), rec.resolved_base_oid);
    git(&repo, &["config", "--unset", "core.hooksPath"]);
    assert!(ws.guarded_git(&rec).is_ok());

    let grafts = repo.join(".git/info/grafts");
    std::fs::create_dir_all(grafts.parent().unwrap()).unwrap();
    std::fs::write(&grafts, format!("{}\n", rec.resolved_base_oid)).unwrap();
    assert!(ws.guarded_git(&rec).is_err());
    assert_eq!(ws.effective_base(&rec).unwrap(), rec.resolved_base_oid);
    std::fs::remove_file(&grafts).unwrap();

    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    std::fs::write(
        rec.worktree_path.join(".git"),
        format!("gitdir: {}\n", other.join(".git").display()),
    )
    .unwrap();
    assert!(ws.comparison_git(&rec).is_err());
    assert!(ws.effective_base(&rec).is_err());
}

fn worktree(ws: &Workspace, repo: PathBuf, workflow: &str) -> tamma_git::WorktreeRecord {
    ws.create(&CreateRequest {
        repo_path: repo,
        workflow_id: workflow.into(),
        base_ref: "refs/heads/main".into(),
        mode: CheckoutMode::Branch,
        start_from_origin: false,
    })
    .unwrap()
}

/// `HEAD` already holds the base's newest commit (the agent merged it, or an older version of
/// Tamma synced it): the sync changes nothing and records it.
#[test]
fn a_sync_with_nothing_to_merge_records_the_base() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = worktree(&ws, repo, "wf-up-to-date");
    push_commit_to_origin(tmp.path(), &bare, "base.txt", "new\n", "base update");
    git(&rec.worktree_path, &["fetch", "origin"]);
    git(&rec.worktree_path, &["merge", "origin/main"]);
    let tip = git(&rec.worktree_path, &["rev-parse", "origin/main"]);
    assert_eq!(ws.effective_base(&rec).unwrap(), rec.resolved_base_oid);
    let held = |rec: &tamma_git::WorktreeRecord| {
        let (git, _) = ws.comparison_git(rec).unwrap();
        ws.held_base_commits(&git, rec).unwrap()
    };
    assert!(held(&rec).contains(&tip));

    for moved in [true, false] {
        assert!(matches!(
            ws.sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
                .unwrap(),
            BranchSyncOutcome::Synced { changed: false, base_moved, .. } if base_moved == moved
        ));
        let now = ws.get(&rec.worktree_id).unwrap();
        assert_eq!(ws.effective_base(&now).unwrap(), tip);
        assert_eq!(now.synced_base_oids.len(), 1, "recorded once");
    }
}

fn commit_locally(repo: &Path, file: &str) {
    std::fs::write(repo.join(file), "local only\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "local only"]);
}

/// A run that lands on the remote gets only what was just fetched: neither a commit only the
/// local base branch has, nor a tracking ref that moved while the remote cannot be reached.
#[test]
fn a_run_landing_on_the_remote_merges_only_a_fetched_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = worktree(&ws, repo.clone(), "wf-lands-remotely");
    let sync = || ws.sync_branch(&rec.worktree_id, LandsOn::Remote).unwrap();
    let base = || {
        ws.effective_base(&ws.get(&rec.worktree_id).unwrap())
            .unwrap()
    };
    commit_locally(&repo, "local.txt");
    assert!(matches!(
        sync(),
        BranchSyncOutcome::Synced {
            changed: false,
            base_unread: None,
            ..
        }
    ));
    assert!(!rec.worktree_path.join("local.txt").exists());

    push_commit_to_origin(tmp.path(), &bare, "base.txt", "new\n", "base update");
    git(&repo, &["fetch", "origin"]);
    let gone = tmp.path().join("gone.git");
    std::fs::rename(&bare, &gone).unwrap();
    assert!(matches!(
        sync(),
        BranchSyncOutcome::Synced {
            changed: false,
            base_unread: Some(BaseUnread::NotFetched),
            ..
        }
    ));
    assert!(!rec.worktree_path.join("base.txt").exists());
    assert_eq!(base(), rec.resolved_base_oid);

    std::fs::rename(&gone, &bare).unwrap();
    assert!(matches!(
        sync(),
        BranchSyncOutcome::Synced {
            changed: true,
            base_unread: None,
            ..
        }
    ));
    assert_eq!(base(), git(&repo, &["rev-parse", "origin/main"]));
}

/// A run that lands on the local base branch gets its commits, and they are the base.
#[test]
fn a_run_landing_locally_records_the_local_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _bare) = init_repo_with_origin(tmp.path());
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = worktree(&ws, repo.clone(), "wf-lands-locally");
    commit_locally(&repo, "local.txt");
    ws.sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(rec.worktree_path.join("local.txt").is_file());
    let now = ws.get(&rec.worktree_id).unwrap();
    assert_eq!(
        ws.effective_base(&now).unwrap(),
        git(&repo, &["rev-parse", "main"])
    );
}

/// The base branch's local and remote commits parted. Whichever came first, the base holds both
/// after the sync, and the run's own commit is not in it.
#[test]
fn a_base_that_parted_keeps_both_sides() {
    for lands in [LandsOn::Remote, LandsOn::LocalBranch] {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, bare) = init_repo_with_origin(tmp.path());
        let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
        let sync = |rec: &tamma_git::WorktreeRecord| ws.sync_branch(&rec.worktree_id, lands);
        let rec = if lands == LandsOn::Remote {
            // The run starts from a commit nobody pushed.
            commit_locally(&repo, "local.txt");
            let rec = worktree(&ws, repo.clone(), "wf-parted");
            push_commit_to_origin(tmp.path(), &bare, "base.txt", "new\n", "base update");
            rec
        } else {
            // The remote's commit comes in first, then the person commits without pulling.
            let rec = worktree(&ws, repo.clone(), "wf-parted");
            push_commit_to_origin(tmp.path(), &bare, "base.txt", "new\n", "base update");
            sync(&rec).unwrap();
            commit_locally(&repo, "local.txt");
            rec
        };
        let wt = &rec.worktree_path;
        std::fs::write(wt.join("feature.txt"), "feat\n").unwrap();
        git(wt, &["add", "."]);
        git(wt, &["commit", "-m", "feat"]);

        assert!(matches!(
            sync(&rec).unwrap(),
            BranchSyncOutcome::Synced { changed: true, .. }
        ));
        let base = ws
            .effective_base(&ws.get(&rec.worktree_id).unwrap())
            .unwrap();
        assert_eq!(
            git(&repo, &["ls-tree", "--name-only", &base]),
            "base.txt\nlocal.txt\nshared.txt"
        );
        // The local branch can still fast-forward to the work.
        git(wt, &["merge-base", "--is-ancestor", "main", "HEAD"]);
        assert!(matches!(
            sync(&rec).unwrap(),
            BranchSyncOutcome::Synced { changed: false, .. }
        ));
    }
}

/// The two sides of the base branch conflict: the newest alone is the base, as with a git that
/// cannot merge them.
#[test]
fn a_base_whose_sides_conflict_is_the_newest_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    commit_locally(&repo, "both.txt");
    let rec = worktree(&ws, repo.clone(), "wf-parted-conflict");
    push_commit_to_origin(tmp.path(), &bare, "both.txt", "theirs\n", "base update");
    let (synced, log) = with_logs(|| ws.sync_branch(&rec.worktree_id, LandsOn::Remote).unwrap());
    assert!(matches!(synced, BranchSyncOutcome::Conflict { .. }));
    // The merge of the two sides was tried, and the log says it was given up.
    assert_eq!(
        log.matches("code=\"parted_bases_not_merged\"").count(),
        1,
        "{log}"
    );
    // The agent merges it and settles the conflict itself.
    let wt = &rec.worktree_path;
    git(wt, &["merge", "-X", "theirs", "--no-edit", "origin/main"]);
    assert!(matches!(
        ws.sync_branch(&rec.worktree_id, LandsOn::Remote).unwrap(),
        BranchSyncOutcome::Synced { changed: false, .. }
    ));
    assert_eq!(
        ws.effective_base(&ws.get(&rec.worktree_id).unwrap())
            .unwrap(),
        git(&repo, &["rev-parse", "origin/main"])
    );
}

/// What `run` returns, and what it logged on this thread.
fn with_logs<T>(run: impl FnOnce() -> T) -> (T, String) {
    #[derive(Clone, Default)]
    struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Log::default();
    let to = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || to.clone())
        .finish();
    let out = tracing::subscriber::with_default(subscriber, run);
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    (out, text)
}

/// The merge of two sides of the base branch has the repository's identity and a pinned date: a
/// sync that runs again makes the same commit.
#[test]
fn the_merge_of_a_parted_base_is_the_same_each_time() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());
    commit_locally(&repo, "local.txt");
    push_commit_to_origin(tmp.path(), &bare, "base.txt", "new\n", "base update");
    let base_of = |name: &str| {
        let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join(name))).unwrap();
        let rec = worktree(&ws, repo.clone(), name);
        ws.sync_branch(&rec.worktree_id, LandsOn::Remote).unwrap();
        ws.effective_base(&ws.get(&rec.worktree_id).unwrap())
            .unwrap()
    };
    let first = base_of("wf-same-one");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(first, base_of("wf-same-two"));
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%an %cn", &first]),
        "Test User Test User"
    );
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%at", &first]),
        git(&repo, &["log", "-1", "--format=%ct", "origin/main"])
    );
}

/// A run that lands on the remote and whose base branch only this computer has: nothing to sync.
#[test]
fn a_base_branch_the_remote_does_not_have_is_named_as_that() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _bare) = init_repo_with_origin(tmp.path());
    git(&repo, &["checkout", "-b", "local-base"]);
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-not-on-remote".into(),
            base_ref: "refs/heads/local-base".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    commit_locally(&repo, "local.txt");
    assert!(matches!(
        ws.sync_branch(&rec.worktree_id, LandsOn::Remote).unwrap(),
        BranchSyncOutcome::Synced {
            changed: false,
            base_moved: false,
            base_unread: Some(BaseUnread::NotOnRemote),
            ..
        }
    ));
}

/// A recorded commit git pruned does not take the base with it.
#[test]
fn a_synced_commit_that_is_gone_is_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _bare) = init_repo_with_origin(tmp.path());
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let mut rec = worktree(&ws, repo, "wf-pruned");
    rec.synced_base_oids = vec!["0123456789".repeat(4)];
    assert_eq!(ws.effective_base(&rec).unwrap(), rec.resolved_base_oid);
}

/// A merge that stopped on a conflict brought nothing in.
#[test]
fn a_sync_that_conflicts_does_not_move_the_effective_base() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo,
            workflow_id: "wf-base-conflict".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    std::fs::write(rec.worktree_path.join("shared.txt"), "branch line\n").unwrap();
    git(&rec.worktree_path, &["commit", "-a", "-m", "branch edit"]);
    push_commit_to_origin(tmp.path(), &bare, "shared.txt", "base line\n", "base edit");
    assert!(matches!(
        ws.sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
            .unwrap(),
        BranchSyncOutcome::Conflict { .. }
    ));
    let now = ws.get(&rec.worktree_id).unwrap();
    assert_eq!(ws.effective_base(&now).unwrap(), rec.resolved_base_oid);
}

#[test]
fn sync_branch_works_in_local_only_repo_without_remote() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("local-repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["config", "user.name", "Test User"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("shared.txt"), "v1\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);

    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-local-sync".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    std::fs::write(rec.worktree_path.join("feature.txt"), "feat\n").unwrap();
    git(&rec.worktree_path, &["add", "feature.txt"]);
    git(&rec.worktree_path, &["commit", "-m", "feat"]);

    // Advance local main cleanly.
    std::fs::write(repo.join("other.txt"), "main update\n").unwrap();
    git(&repo, &["add", "other.txt"]);
    git(&repo, &["commit", "-m", "main update"]);

    let synced = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        synced,
        BranchSyncOutcome::Synced { changed: true, .. }
    ));

    let again = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        again,
        BranchSyncOutcome::Synced { changed: false, .. }
    ));
}

#[test]
fn sync_branch_falls_back_when_base_exists_only_locally() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _bare) = init_repo_with_origin(tmp.path());

    // Create a local-only base branch that does NOT exist on `origin`.
    git(&repo, &["checkout", "-b", "local-base"]);
    std::fs::write(repo.join("local-base.txt"), "v1\n").unwrap();
    git(&repo, &["add", "local-base.txt"]);
    git(&repo, &["commit", "-m", "local base v1"]);

    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-local-only-base".into(),
            base_ref: "refs/heads/local-base".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    std::fs::write(rec.worktree_path.join("feature.txt"), "feat\n").unwrap();
    git(&rec.worktree_path, &["add", "feature.txt"]);
    git(&rec.worktree_path, &["commit", "-m", "feat"]);

    // Advance the local-only base branch locally.
    std::fs::write(repo.join("local-base.txt"), "v2\n").unwrap();
    git(&repo, &["add", "local-base.txt"]);
    git(&repo, &["commit", "-m", "local base v2"]);

    let synced = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        synced,
        BranchSyncOutcome::Synced { changed: true, .. }
    ));
    assert_eq!(
        std::fs::read_to_string(rec.worktree_path.join("local-base.txt")).unwrap(),
        "v2\n"
    );

    let again = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        again,
        BranchSyncOutcome::Synced { changed: false, .. }
    ));
}

#[test]
fn sync_branch_falls_back_when_remote_is_unreachable() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());

    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-offline-sync".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    // Remove the bare remote so `git fetch origin` fails (simulating offline / no credentials).
    std::fs::remove_dir_all(&bare).unwrap();

    std::fs::write(rec.worktree_path.join("feature.txt"), "feat\n").unwrap();
    git(&rec.worktree_path, &["add", "feature.txt"]);
    git(&rec.worktree_path, &["commit", "-m", "feat"]);

    let uptodate = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        uptodate,
        BranchSyncOutcome::Synced { changed: false, .. }
    ));

    // A local commit on `main` is still picked up via the local ref fallback.
    std::fs::write(repo.join("offline-base.txt"), "local main\n").unwrap();
    git(&repo, &["add", "offline-base.txt"]);
    git(&repo, &["commit", "-m", "local main commit"]);

    let moved = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        moved,
        BranchSyncOutcome::Synced { changed: true, .. }
    ));
    assert_eq!(
        std::fs::read_to_string(rec.worktree_path.join("offline-base.txt")).unwrap(),
        "local main\n"
    );

    // A worktree pinned to `refs/remotes/origin/main` also falls back to the local tracking ref.
    let remote_rec = ws
        .create(&CreateRequest {
            repo_path: repo,
            workflow_id: "wf-offline-remote-ref".into(),
            base_ref: "refs/remotes/origin/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let remote_fallback = ws
        .sync_branch(&remote_rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        remote_fallback,
        BranchSyncOutcome::Synced { changed: false, .. }
    ));
}

#[test]
fn remove_deletes_managed_branch_after_sync_moves_head() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, bare) = init_repo_with_origin(tmp.path());

    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-sync-cleanup".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let branch = rec.branch.clone().unwrap();

    push_commit_to_origin(tmp.path(), &bare, "base.txt", "from base\n", "base update");
    let synced = ws
        .sync_branch(&rec.worktree_id, LandsOn::LocalBranch)
        .unwrap();
    assert!(matches!(
        synced,
        BranchSyncOutcome::Synced { changed: true, .. }
    ));

    let removed = ws
        .remove(&rec.worktree_id, &RemoveOptions::default())
        .unwrap();
    assert!(
        removed.branch_retained.is_none(),
        "managed branch whose tip matches recorded head should be deleted: {removed:?}"
    );
    let exists = Command::new("git")
        .current_dir(&repo)
        .args(["rev-parse", "--verify", "--quiet", &branch])
        .status()
        .unwrap();
    assert!(!exists.success(), "managed branch {branch} was left behind");
}
