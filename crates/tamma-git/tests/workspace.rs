//! D2-3 acceptance fixtures against real system Git.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use tamma_git::checkpoint::SkipReason;
use tamma_git::diff::{DiffRequest, FileStatus, Layout};
use tamma_git::{
    AttributionStatus, CheckoutMode, CreateRequest, FailPoint, GitError, IntegrationMode,
    Ownership, RemoveOptions, RepoIdentity, RestoreRefusal, RestoreRequest, RowKind, Workspace,
    WorkspaceConfig,
};

/// Runs git with a fixed identity and an isolated config, asserting success.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // Never let a test-side read (e.g. `status`) opportunistically refresh the real index.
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

fn write(dir: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, content).unwrap();
}

fn commit_all(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--no-verify", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        write(&repo, "README.md", "hello\n");
        commit_all(&repo, "init");
        Fx {
            _tmp: tmp,
            base,
            repo,
        }
    }

    fn config(&self) -> WorkspaceConfig {
        WorkspaceConfig::new(self.base.join("home/worktrees"))
    }

    fn workspace(&self) -> Workspace {
        Workspace::open(self.config()).unwrap()
    }

    fn create(&self, ws: &Workspace, wf: &str, base: &str) -> tamma_git::WorktreeRecord {
        ws.create(&CreateRequest {
            repo_path: self.repo.clone(),
            workflow_id: wf.into(),
            base_ref: base.into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap()
    }
}

fn req(repo: &Path, wf: &str, base: &str) -> CreateRequest {
    CreateRequest {
        repo_path: repo.to_path_buf(),
        workflow_id: wf.into(),
        base_ref: base.into(),
        mode: CheckoutMode::Branch,
        start_from_origin: false,
    }
}

// ---------------------------------------------------------------------------------------------
// AC1
// ---------------------------------------------------------------------------------------------

#[test]
fn base_ref_and_registry() {
    let fx = Fx::new();
    let c1 = git(&fx.repo, &["rev-parse", "HEAD"]);
    git(&fx.repo, &["checkout", "-q", "-b", "feature"]);
    write(&fx.repo, "feature.txt", "feature\n");
    let c2 = commit_all(&fx.repo, "feature");
    git(&fx.repo, &["checkout", "-q", "main"]);
    write(&fx.repo, "main.txt", "main\n");
    let c3 = commit_all(&fx.repo, "main moves on");
    git(
        &fx.repo,
        &["update-ref", "refs/remotes/origin/release", &c1],
    );
    let ws = fx.workspace();

    // The repo defaults to main (c3) but the worktree starts exactly at the requested branch.
    let a = fx.create(&ws, "wf-a", "feature");
    assert_eq!(a.resolved_base_oid, c2);
    assert_eq!(a.head.as_deref(), Some(c2.as_str()));
    assert_eq!(a.resolved_base_ref.as_deref(), Some("refs/heads/feature"));
    assert!(a.worktree_path.join("feature.txt").exists());
    assert!(!a.worktree_path.join("main.txt").exists());
    assert_eq!(a.ownership_state, Ownership::Active);
    assert!(a.worktree_path.starts_with(ws.root()));

    // Commit id (short) and remote-tracking refs.
    let b = fx.create(&ws, "wf-b", &c1[..10]);
    assert_eq!(b.head.as_deref(), Some(c1.as_str()));
    let r = fx.create(&ws, "wf-r", "origin/release");
    assert_eq!(
        r.resolved_base_ref.as_deref(),
        Some("refs/remotes/origin/release")
    );
    let h = fx.create(&ws, "wf-h", "HEAD");
    assert_eq!(h.head.as_deref(), Some(c3.as_str()));

    // Distinct paths and refs.
    assert_ne!(a.worktree_path, b.worktree_path);
    assert_ne!(a.branch, b.branch);
    assert_eq!(a.branch.as_deref(), Some("refs/heads/tamma/wf-a"));

    // Invalid and ambiguous refs fail clearly without creating anything.
    for bad in ["nope", "main~1", "-x", "a..b", "HEAD@{1}"] {
        let err = ws.create(&req(&fx.repo, "wf-bad", bad)).unwrap_err();
        assert!(matches!(err, GitError::InvalidRef { .. }), "{bad}: {err}");
    }
    git(&fx.repo, &["tag", "feature", &c1]);
    let err = ws.create(&req(&fx.repo, "wf-amb", "feature")).unwrap_err();
    match err {
        GitError::AmbiguousRef { candidates, .. } => {
            assert!(candidates.contains(&"refs/heads/feature".to_owned()));
            assert!(candidates.contains(&"refs/tags/feature".to_owned()));
        }
        other => panic!("expected ambiguity, got {other}"),
    }
    assert!(ws
        .list(None)
        .unwrap()
        .iter()
        .all(|w| w.workflow_id != "wf-amb"));
    let err = ws.create(&req(&fx.repo, "../escape", "main")).unwrap_err();
    assert!(matches!(err, GitError::InvalidWorkflowId(_)));

    // A workflow gets one worktree.
    let err = ws.create(&req(&fx.repo, "wf-a", "main")).unwrap_err();
    assert!(matches!(err, GitError::Conflict(_)));

    // Parallel acquisitions: distinct workflows both succeed; the same workflow wins once.
    let ws = Arc::new(ws);
    let handles: Vec<_> = ["wf-p1", "wf-p2", "wf-same", "wf-same"]
        .into_iter()
        .map(|wf| {
            let ws = ws.clone();
            let repo = fx.repo.clone();
            std::thread::spawn(move || ws.create(&req(&repo, wf, "main")))
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(results[0].is_ok() && results[1].is_ok());
    assert_eq!(results[2..].iter().filter(|r| r.is_ok()).count(), 1);
    let p1 = results[0].as_ref().unwrap();
    let p2 = results[1].as_ref().unwrap();
    assert_ne!(p1.worktree_path, p2.worktree_path);

    // Listing through a linked-worktree alias finds the same repository.
    let listed = ws.list(Some(&a.worktree_path)).unwrap();
    assert_eq!(listed.len(), 7);
    let porcelain = git(&fx.repo, &["worktree", "list", "--porcelain"]);
    assert!(porcelain.contains("tamma/wf-a"));
    assert!(porcelain.contains("locked"));
}

// ---------------------------------------------------------------------------------------------
// AC2
// ---------------------------------------------------------------------------------------------

#[test]
fn coordination_and_orphan_reconcile() {
    let fx_a = Fx::new();
    let fx_b = Fx::new();
    let ws = Arc::new(fx_a.workspace());

    // Aliases of one repository share one lock key.
    let wt = fx_a.create(&ws, "wf-seed", "main");
    #[cfg(unix)]
    let alias = {
        let alias = fx_a.base.join("alias");
        std::os::unix::fs::symlink(&fx_a.repo, &alias).unwrap();
        alias
    };
    #[cfg(not(unix))]
    let alias = fx_a.repo.clone();
    let id_main = RepoIdentity::discover(ws.git(), &fx_a.repo).unwrap();
    let id_alias = RepoIdentity::discover(ws.git(), &alias).unwrap();
    let id_linked = RepoIdentity::discover(ws.git(), &wt.worktree_path).unwrap();
    let id_b = RepoIdentity::discover(ws.git(), &fx_b.repo).unwrap();
    assert_eq!(id_main.common_dir, id_alias.common_dir);
    assert_eq!(id_main.common_dir, id_linked.common_dir);
    assert_ne!(id_main.common_dir, id_b.common_dir);

    // Hold repo A: a same-repo mutation through an alias waits; repo B proceeds.
    let guard = ws.locks().lock(&id_linked);
    let (tx, rx) = mpsc::channel();
    {
        let ws = ws.clone();
        let alias = alias.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
            let r = ws.create(&req(&alias, "wf-blocked", "main"));
            tx.send(("a", r.is_ok())).unwrap();
        });
    }
    {
        let ws = ws.clone();
        let repo_b = fx_b.repo.clone();
        std::thread::spawn(move || {
            let r = ws.create(&req(&repo_b, "wf-free", "main"));
            tx.send(("b", r.is_ok())).unwrap();
        });
    }
    let first = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(
        first,
        ("b", true),
        "distinct repo progresses while A is held"
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "A waits"
    );
    drop(guard);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(20)).unwrap(),
        ("a", true)
    );

    // Crash right after `git worktree add`, before the registry is finalized.
    let mut crashing = fx_a.config();
    crashing.fail_point = Some(FailPoint::AfterWorktreeAdd);
    let crashed = Workspace::open(crashing).unwrap();
    let err = crashed
        .create(&req(&fx_a.repo, "wf-crash", "main"))
        .unwrap_err();
    assert!(matches!(err, GitError::FailPoint(_)));
    drop(crashed);

    // Another crash whose checkout was then deregistered behind our back (dirty, foreign).
    let mut crashing = fx_a.config();
    crashing.fail_point = Some(FailPoint::AfterWorktreeAdd);
    let crashed = Workspace::open(crashing).unwrap();
    let _ = crashed.create(&req(&fx_a.repo, "wf-lost", "main"));
    drop(crashed);

    let restarted = fx_a.workspace();
    let pending: Vec<_> = restarted
        .list(None)
        .unwrap()
        .into_iter()
        .filter(|w| w.ownership_state == Ownership::Pending)
        .collect();
    assert_eq!(pending.len(), 2);
    let lost = pending.iter().find(|w| w.workflow_id == "wf-lost").unwrap();
    write(&lost.worktree_path, "precious.txt", "user work\n");
    let admin = id_main.common_dir.join("worktrees/wf-lost");
    std::fs::remove_dir_all(admin).unwrap();
    // A foreign directory under the managed folder.
    let foreign = restarted.root().join(&id_main.repo_id).join("stranger");
    write(&foreign, "keep.txt", "not ours\n");
    // An active worktree removed outside the daemon.
    let gone = restarted.list(None).unwrap();
    let seed = gone.iter().find(|w| w.workflow_id == "wf-seed").unwrap();
    git(
        &fx_a.repo,
        &["worktree", "unlock", seed.worktree_path.to_str().unwrap()],
    );
    git(
        &fx_a.repo,
        &[
            "worktree",
            "remove",
            "--force",
            seed.worktree_path.to_str().unwrap(),
        ],
    );

    let report = restarted.reconcile().unwrap();
    let crash = restarted
        .list(None)
        .unwrap()
        .into_iter()
        .find(|w| w.workflow_id == "wf-crash")
        .unwrap();
    assert_eq!(report.promoted, vec![crash.worktree_id.clone()]);
    assert_eq!(crash.ownership_state, Ownership::Active);
    assert!(report.orphaned.contains(&lost.worktree_id));
    assert!(report.missing.contains(&seed.worktree_id));
    assert!(report.foreign_paths.contains(&foreign));
    assert!(
        lost.worktree_path.join("precious.txt").exists(),
        "dirty path survives"
    );
    assert!(foreign.join("keep.txt").exists(), "foreign path survives");

    // Orphaned content is never deleted, even on explicit removal.
    let err = restarted
        .remove(
            &lost.worktree_id,
            &RemoveOptions {
                force: true,
                expected_generation: None,
            },
        )
        .unwrap_err();
    assert!(matches!(err, GitError::Conflict(_)));
    assert!(lost.worktree_path.join("precious.txt").exists());

    // Dirty active worktrees need force.
    write(&crash.worktree_path, "wip.txt", "draft\n");
    let err = restarted
        .remove(&crash.worktree_id, &RemoveOptions::default())
        .unwrap_err();
    assert!(matches!(err, GitError::Dirty { .. }));
    assert!(crash.worktree_path.join("wip.txt").exists());
    let out = restarted
        .remove(
            &crash.worktree_id,
            &RemoveOptions {
                force: true,
                expected_generation: Some(1),
            },
        )
        .unwrap();
    assert!(out.branch_retained.is_none());
    assert!(!crash.worktree_path.exists());
    assert!(git(&fx_a.repo, &["branch", "--list", "tamma/wf-crash"]).is_empty());

    // Reconciling again is idempotent.
    let again = restarted.reconcile().unwrap();
    assert!(again.promoted.is_empty());
}

// ---------------------------------------------------------------------------------------------
// AC3
// ---------------------------------------------------------------------------------------------

fn index_bytes(ws: &Workspace, wt: &Path) -> Vec<u8> {
    let path = git(
        wt,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let _ = ws;
    std::fs::read(path).unwrap()
}

#[test]
fn checkpoint_preserves_index() {
    let fx = Fx::new();
    write(&fx.repo, ".gitignore", "*.log\n");
    write(&fx.repo, "a.txt", "a1\na2\n");
    write(&fx.repo, "b.txt", "b1\n");
    write(&fx.repo, "del.txt", "gone soon\n");
    write(
        &fx.repo,
        "ren.txt",
        "line 1\nline 2\nline 3\nline 4\nline 5\n",
    );
    write(&fx.repo, "bin.dat", [0u8, 1, 2, 3, 0, 255]);
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.txt", fx.repo.join("link")).unwrap();
    commit_all(&fx.repo, "fixtures");
    let mut config = fx.config();
    config.max_snapshot_file_bytes = 1024;
    let ws = Workspace::open(config).unwrap();
    let rec = fx.create(&ws, "wf-cp", "main");
    let wt = rec.worktree_path.clone();

    // Dirty start the user owns, including a staged change.
    write(&wt, "a.txt", "a1 staged\na2\n");
    git(&wt, &["add", "a.txt"]);
    let index0 = index_bytes(&ws, &wt);
    let status0 = git(&wt, &["status", "--porcelain=v1"]);

    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "run-1", "turn-1")
        .unwrap();
    assert_eq!(index_bytes(&ws, &wt), index0, "begin preserves the index");
    assert!(cp.before.index_tree.is_some());

    // The turn: staged, unstaged, delete, rename, untracked, ignored, binary, Unicode, symlink.
    write(&wt, "a.txt", "a1 staged\na2\na3 unstaged\n");
    write(&wt, "b.txt", "b1\nb2\n");
    std::fs::remove_file(wt.join("del.txt")).unwrap();
    git(&wt, &["mv", "ren.txt", "renamed.txt"]);
    write(&wt, "new.txt", "brand new\n");
    write(&wt, "debug.log", "ignored\n");
    write(&wt, "bin.dat", [0u8, 9, 9, 9, 0, 255, 7]);
    write(&wt, "ünïcödé/日本.txt", "こんにちは\n");
    write(&wt, "huge.bin", vec![b'x'; 4096]);
    #[cfg(unix)]
    {
        std::fs::remove_file(wt.join("link")).unwrap();
        std::os::unix::fs::symlink("b.txt", wt.join("link")).unwrap();
    }
    let index1 = index_bytes(&ws, &wt);
    let status1 = git(&wt, &["status", "--porcelain=v1"]);
    assert_ne!(status0, status1);

    let cp = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    assert_eq!(index_bytes(&ws, &wt), index1, "end preserves the index");
    assert_eq!(git(&wt, &["status", "--porcelain=v1"]), status1);
    let after = cp.after.clone().unwrap();
    assert_eq!(cp.attribution.status, AttributionStatus::Clean);
    assert!(after
        .skipped
        .iter()
        .any(|s| s.path == "huge.bin" && s.reason == SkipReason::TooLarge && s.size == Some(4096)));
    // Staged tree differs from the full content tree (unstaged edits are only in `tree`).
    assert_ne!(after.index_tree.as_deref(), Some(after.tree.as_str()));

    let tree_files = git(&wt, &["ls-tree", "-r", "--name-only", &after.commit]);
    assert!(tree_files.contains("new.txt"));
    assert!(tree_files.contains("renamed.txt"));
    assert!(!tree_files.contains("del.txt"));
    assert!(!tree_files.contains("debug.log"));
    assert!(!tree_files.contains("huge.bin"));
    assert_eq!(
        git(&wt, &["show", &format!("{}:a.txt", after.commit)]),
        "a1 staged\na2\na3 unstaged"
    );

    let page = ws
        .turn_diff(&cp.checkpoint_id, &DiffRequest::default())
        .unwrap();
    let find = |p: &str| {
        page.files
            .iter()
            .find(|f| f.path == p)
            .unwrap_or_else(|| panic!("{p}"))
    };
    // The user's pre-turn staged edit is not part of the turn.
    let a = find("a.txt");
    assert_eq!(a.status, FileStatus::Modified);
    let adds: Vec<_> = a.hunks[0]
        .rows
        .iter()
        .filter(|r| r.kind == RowKind::Add)
        .collect();
    assert_eq!(adds.len(), 1);
    assert_eq!(adds[0].text, "a3 unstaged");
    assert_eq!(find("b.txt").status, FileStatus::Modified);
    assert_eq!(find("del.txt").status, FileStatus::Deleted);
    let renamed = find("renamed.txt");
    assert_eq!(renamed.status, FileStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("ren.txt"));
    assert_eq!(find("new.txt").status, FileStatus::Added);
    let bin = find("bin.dat");
    assert!(bin.binary);
    assert_eq!((bin.old_size, bin.new_size), (Some(6), Some(7)));
    assert_eq!(find("ünïcödé/日本.txt").status, FileStatus::Added);
    #[cfg(unix)]
    {
        let link = find("link");
        assert_eq!(link.new_mode, "120000");
        assert!(link.hunks[0].rows.iter().any(|r| r.text == "b.txt"));
    }
    assert!(page
        .files
        .iter()
        .all(|f| f.path != "debug.log" && f.path != "huge.bin"));

    // Pins keep the snapshot commits reachable.
    let pins = git(
        &fx.repo,
        &["for-each-ref", "--format=%(refname)", "refs/tamma/cp/"],
    );
    assert!(pins.contains(&format!("{}/before", cp.checkpoint_id)));
    assert!(pins.contains(&format!("{}/after", cp.checkpoint_id)));
}

// ---------------------------------------------------------------------------------------------
// AC4
// ---------------------------------------------------------------------------------------------

fn paths(ws: &Workspace, cp: &str) -> Vec<(usize, String)> {
    ws.turn_diff(cp, &DiffRequest::default())
        .unwrap()
        .files
        .into_iter()
        .map(|f| (f.segment, f.path))
        .collect()
}

#[test]
fn integration_provenance_matrix() {
    // Fast-forward: incoming-only file vanishes; edits on both sides stay.
    {
        let fx = Fx::new();
        let ws = fx.workspace();
        let rec = fx.create(&ws, "wf-ff", "main");
        let wt = &rec.worktree_path;
        write(&fx.repo, "incoming.txt", "upstream\n");
        commit_all(&fx.repo, "upstream change");
        let cp = ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
        write(wt, "agent1.txt", "before integration\n");
        let cp_i = ws
            .integrate(&cp.checkpoint_id, "main", IntegrationMode::FastForward)
            .unwrap();
        assert_eq!(cp_i.boundaries.len(), 1);
        let payload = fx
            .workspace()
            .checkpoint(&cp.checkpoint_id)
            .unwrap()
            .event_payload();
        let boundary = &payload["incoming_boundaries"][0];
        assert_eq!(
            boundary["target_oid"],
            git(&fx.repo, &["rev-parse", "main"])
        );
        assert_eq!(boundary["target_ref"], "main");
        assert_eq!(boundary["conflicted"], false);
        for key in ["pre", "post"] {
            assert_eq!(
                git(wt, &["cat-file", "-t", boundary[key].as_str().unwrap()]),
                "commit"
            );
        }
        assert!(wt.join("incoming.txt").exists());
        write(wt, "agent2.txt", "after integration\n");
        let cp = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
        assert_eq!(
            cp.attribution.status,
            AttributionStatus::Clean,
            "{:?}",
            cp.attribution
        );
        let p = paths(&ws, &cp.checkpoint_id);
        assert_eq!(p, vec![(0, "agent1.txt".into()), (1, "agent2.txt".into())]);
    }

    // Merge with overlapping same-file edits: authored segments survive, incoming lines do not.
    {
        let fx = Fx::new();
        write(&fx.repo, "shared.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n");
        commit_all(&fx.repo, "shared");
        let ws = fx.workspace();
        let rec = fx.create(&ws, "wf-merge", "main");
        let wt = &rec.worktree_path;
        write(
            &fx.repo,
            "shared.txt",
            "1\n2\n3\n4\n5\n6\n7\n8\n9\nTEN upstream\n",
        );
        write(&fx.repo, "incoming.txt", "upstream\n");
        commit_all(&fx.repo, "upstream");

        let cp = ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
        write(wt, "shared.txt", "ONE agent\n2\n3\n4\n5\n6\n7\n8\n9\n10\n");
        commit_all(wt, "agent commit"); // local-only commit: still attributable
        ws.integrate(&cp.checkpoint_id, "main", IntegrationMode::Merge)
            .unwrap();
        let merged = std::fs::read_to_string(wt.join("shared.txt")).unwrap();
        assert!(merged.starts_with("ONE agent") && merged.contains("TEN upstream"));
        write(wt, "shared.txt", merged.replace("5\n", "FIVE agent\n"));
        let cp = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
        assert!(cp.attribution.is_clean(), "{:?}", cp.attribution);
        let page = ws
            .turn_diff(&cp.checkpoint_id, &DiffRequest::default())
            .unwrap();
        let p: Vec<_> = page
            .files
            .iter()
            .map(|f| (f.segment, f.path.as_str()))
            .collect();
        assert_eq!(p, vec![(0, "shared.txt"), (1, "shared.txt")]);
        let texts: Vec<String> = page
            .files
            .iter()
            .flat_map(|f| f.hunks.iter().flat_map(|h| h.rows.iter()))
            .filter(|r| r.kind == RowKind::Add)
            .map(|r| r.text.clone())
            .collect();
        assert_eq!(texts, vec!["ONE agent", "FIVE agent"]);
    }

    // Unresolved conflict: uncertain, preserved.
    {
        let fx = Fx::new();
        write(&fx.repo, "c.txt", "base\n");
        commit_all(&fx.repo, "c");
        let ws = fx.workspace();
        let rec = fx.create(&ws, "wf-conflict", "main");
        let wt = &rec.worktree_path;
        write(&fx.repo, "c.txt", "upstream\n");
        commit_all(&fx.repo, "upstream");
        let cp = ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
        write(wt, "c.txt", "agent\n");
        commit_all(wt, "agent");
        let cp = ws
            .integrate(&cp.checkpoint_id, "main", IntegrationMode::Merge)
            .unwrap();
        assert!(cp.boundaries[0].conflicted);
        assert_eq!(cp.attribution.status, AttributionStatus::Uncertain);
        assert!(cp.attribution.reasons[0].contains("conflict"));
        git(wt, &["merge", "--abort"]);
    }

    // Dirty start: the user's pre-existing edits are not turn edits.
    {
        let fx = Fx::new();
        let ws = fx.workspace();
        let rec = fx.create(&ws, "wf-dirty", "main");
        let wt = &rec.worktree_path;
        write(wt, "README.md", "user edit\n");
        let cp = ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
        write(wt, "agent.txt", "agent\n");
        let cp = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
        assert_eq!(paths(&ws, &cp.checkpoint_id), vec![(0, "agent.txt".into())]);
    }

    // Out-of-band HEAD change (unobserved pull): attribution uncertainty.
    {
        let fx = Fx::new();
        let ws = fx.workspace();
        let rec = fx.create(&ws, "wf-oob", "main");
        let wt = &rec.worktree_path;
        write(&fx.repo, "incoming.txt", "upstream\n");
        commit_all(&fx.repo, "upstream");
        let cp = ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
        write(wt, "agent.txt", "agent\n");
        git(wt, &["merge", "-q", "--ff-only", "main"]);
        let cp = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
        assert_eq!(cp.attribution.status, AttributionStatus::Uncertain);
        assert!(
            cp.attribution.reasons[0].contains("without a managed integration")
                || cp.attribution.reasons[0].contains("no managed integration")
        );
    }
}

// ---------------------------------------------------------------------------------------------
// AC5
// ---------------------------------------------------------------------------------------------

/// Hunk headers and `<prefix><text>` lines of `git diff` for one path.
fn git_patch_lines(wt: &Path, from: &str, to: &str, path: &str) -> Vec<String> {
    let out = git(wt, &["diff", "--no-color", "-U3", from, to, "--", path]);
    out.lines()
        .skip_while(|l| !l.starts_with("@@"))
        .map(|l| {
            if l.starts_with("@@") {
                l.split(" @@").next().unwrap().to_owned()
            } else {
                l.to_owned()
            }
        })
        .collect()
}

#[test]
fn diff_paging_and_guarded_restore() {
    let fx = Fx::new();
    let original: String = (1..=1000).map(|i| format!("line {i}\n")).collect();
    write(&fx.repo, "mid.txt", &original);
    commit_all(&fx.repo, "mid");
    let ws = fx.workspace();
    let rec = fx.create(&ws, "wf-diff", "main");
    let wt = rec.worktree_path.clone();
    git(&wt, &["config", "user.name", "Test"]);

    let cp = ws.checkpoint_begin(&rec.worktree_id, "r", "t1").unwrap();
    // Open checkpoints cannot be restored.
    let open = ws.restore(
        &cp.checkpoint_id,
        &RestoreRequest {
            expected_generation: rec.generation,
            require_provider_rollback: false,
            provider_rollback_supported: false,
        },
    );
    assert!(matches!(
        open,
        Err(GitError::RestoreRefused(RestoreRefusal::CheckpointOpen))
    ));

    let big: String = (1..=5000).map(|i| format!("generated {i}\n")).collect();
    write(&wt, "big.txt", &big);
    let edited: String = (1..=1000)
        .map(|i| {
            if i % 100 == 0 {
                format!("EDIT {i}\n")
            } else {
                format!("line {i}\n")
            }
        })
        .collect();
    write(&wt, "mid.txt", &edited);
    let cp = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    let after = cp.after.clone().unwrap();

    // Page through everything with a small row budget, for both layouts.
    let mut collected: Vec<Vec<String>> = Vec::new();
    for layout in [Layout::Unified, Layout::Split] {
        let mut per_file: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        let mut big_new_lines = Vec::new();
        let mut cursor = None;
        let mut pages = 0;
        loop {
            let page = ws
                .turn_diff(
                    &cp.checkpoint_id,
                    &DiffRequest {
                        cursor,
                        max_rows: Some(700),
                        layout,
                    },
                )
                .unwrap();
            assert_eq!(page.layout, layout);
            assert_eq!(page.total_files, 2);
            pages += 1;
            for f in &page.files {
                let lines = per_file.entry(f.path.clone()).or_default();
                for h in &f.hunks {
                    if h.row_offset == 0 {
                        lines.push(format!(
                            "@@ -{},{} +{},{}",
                            h.old_start, h.old_lines, h.new_start, h.new_lines
                        ));
                    }
                    for r in &h.rows {
                        let prefix = match r.kind {
                            RowKind::Context => " ",
                            RowKind::Add => "+",
                            RowKind::Delete => "-",
                            RowKind::NoNewline => "",
                        };
                        lines.push(format!("{prefix}{}", r.text));
                        if f.path == "big.txt" {
                            big_new_lines.push(r.new_line.unwrap());
                        }
                    }
                }
            }
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert!(
            pages >= 8,
            "5k rows at 700 per page span many pages ({pages})"
        );
        assert_eq!(big_new_lines, (1..=5000).collect::<Vec<u32>>());
        for path in ["big.txt", "mid.txt"] {
            let expected = git_patch_lines(&wt, &cp.before.commit, &after.commit, path);
            let got = &per_file[path];
            assert_eq!(
                got, &expected,
                "{path} matches git's patch order and coordinates"
            );
        }
        collected.push(per_file.into_values().flatten().collect());
    }
    assert_eq!(
        collected[0], collected[1],
        "unified and split page identical rows"
    );

    let base_req = RestoreRequest {
        expected_generation: rec.generation,
        require_provider_rollback: false,
        provider_rollback_supported: false,
    };
    let index_before = index_bytes(&ws, &wt);

    // Stale generation.
    let err = ws
        .restore(
            &cp.checkpoint_id,
            &RestoreRequest {
                expected_generation: 99,
                ..base_req.clone()
            },
        )
        .unwrap_err();
    assert!(matches!(
        err,
        GitError::RestoreRefused(RestoreRefusal::GenerationMismatch { expected: 99, .. })
    ));
    // Unsupported native rollback.
    let err = ws
        .restore(
            &cp.checkpoint_id,
            &RestoreRequest {
                require_provider_rollback: true,
                ..base_req.clone()
            },
        )
        .unwrap_err();
    assert!(matches!(
        err,
        GitError::RestoreRefused(RestoreRefusal::ProviderRollbackUnsupported)
    ));
    // Concurrent edit after the checkpoint.
    write(&wt, "mid.txt", format!("{edited}late edit\n"));
    let err = ws.restore(&cp.checkpoint_id, &base_req).unwrap_err();
    match err {
        GitError::RestoreRefused(RestoreRefusal::WorktreeChanged { paths }) => {
            assert_eq!(paths, vec!["mid.txt".to_owned()])
        }
        other => panic!("expected WorktreeChanged, got {other}"),
    }
    // Nothing was written by any refused attempt.
    assert!(wt.join("big.txt").exists());
    assert!(std::fs::read_to_string(wt.join("mid.txt"))
        .unwrap()
        .ends_with("late edit\n"));
    assert_eq!(index_bytes(&ws, &wt), index_before);

    // Back to the sealed state: the restore goes through and lands exactly on `before`.
    write(&wt, "mid.txt", &edited);
    let out = ws.restore(&cp.checkpoint_id, &base_req).unwrap();
    assert_eq!(out.removed_paths, vec!["big.txt".to_owned()]);
    assert_eq!(out.restored_paths, vec!["mid.txt".to_owned()]);
    assert_eq!(out.generation, rec.generation + 1);
    assert!(!wt.join("big.txt").exists());
    assert_eq!(
        std::fs::read_to_string(wt.join("mid.txt")).unwrap(),
        original
    );
    assert_eq!(ws.snapshot(&wt).unwrap().tree, cp.before.tree);
    assert_eq!(
        index_bytes(&ws, &wt),
        index_before,
        "restore leaves the index alone"
    );

    // A second restore of the same checkpoint is refused (generation moved).
    let err = ws.restore(&cp.checkpoint_id, &base_req).unwrap_err();
    assert!(matches!(err, GitError::RestoreRefused(_)));
}

#[test]
fn prune_preserves_unmerged_and_dirty_runs() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "legacy", "HEAD");
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "legacy", "implement-g1")
        .unwrap();
    write(&rec.worktree_path, "reviewed.txt", "reviewed");
    let head = ws
        .checkpoint_end(&cp.checkpoint_id)
        .unwrap()
        .after
        .unwrap()
        .commit;
    git(&rec.worktree_path, &["reset", "--mixed", &head]);
    ws.prune_merged(&fx.repo).unwrap();
    assert!(rec.worktree_path.exists());
    git(&fx.repo, &["merge", "--ff-only", &head]);
    write(&rec.worktree_path, "reviewed.txt", "later edit");
    ws.prune_merged(&fx.repo).unwrap();
    assert!(rec.worktree_path.exists());
    write(&rec.worktree_path, "reviewed.txt", "reviewed");
    ws.prune_merged(&fx.repo).unwrap();
    assert!(!rec.worktree_path.exists());
    assert!(git(&fx.repo, &["branch", "--list", "tamma/*"]).is_empty());
}

#[test]
fn removal_keeps_a_pushed_branch_and_its_checkpoint() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "wf-kept", "HEAD");
    let short = rec
        .branch
        .as_deref()
        .unwrap()
        .trim_start_matches("refs/heads/");
    assert!(!ws.branch_pushed(&rec).unwrap());
    write(&rec.worktree_path, "wip.txt", "draft\n");
    let cp = ws.capture_failed(&rec.worktree_id).unwrap();
    // A remote-tracking ref is the local evidence of a push.
    git(
        &fx.repo,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{short}"),
            &rec.resolved_base_oid,
        ],
    );
    assert!(ws.branch_pushed(&rec).unwrap());

    let out = ws.remove_failed(&cp, true).unwrap();
    assert_eq!(out.branch_retained.as_deref(), Some(short));
    assert!(!rec.worktree_path.exists());
    assert_eq!(git(&fx.repo, &["rev-parse", "--verify", short]).len(), 40);
    assert!(ws.list(None).unwrap().is_empty());
    assert_eq!(
        git(
            &fx.repo,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/tamma/cp/{}/after", cp.checkpoint_id)
            ]
        )
        .len(),
        40,
        "the snapshot stays pinned for inspection"
    );
}

#[test]
fn worktree_status_reports_dirty_ahead_behind_and_size() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "wf-status", "main");

    // Fresh checkout is clean, 0 ahead / 0 behind, with size matching only tracked files (no .git).
    let clean = ws.status(&rec);
    assert_eq!(clean.dirty, Some(false));
    assert_eq!(clean.ahead, Some(0));
    assert_eq!(clean.behind, Some(0));
    assert_eq!(clean.size_bytes, Some(6)); // "hello\n"
    assert_eq!(clean.size_approximate, Some(false));

    // Uncommitted change makes it dirty and increases size_bytes.
    write(&rec.worktree_path, "notes.txt", "1234567890");
    let dirty = ws.status(&rec);
    assert_eq!(dirty.dirty, Some(true));
    assert_eq!(dirty.ahead, Some(0));
    assert_eq!(dirty.behind, Some(0));
    assert_eq!(dirty.size_bytes, Some(16));
    assert_eq!(dirty.size_approximate, Some(false));

    // Committing makes it clean again and ahead 1 vs its recorded base commit.
    commit_all(&rec.worktree_path, "add notes");
    let ahead = ws.status(&rec);
    assert_eq!(ahead.dirty, Some(false));
    assert_eq!(ahead.ahead, Some(1));
    assert_eq!(ahead.behind, Some(0));
    assert_eq!(ahead.size_bytes, Some(16));
    assert_eq!(ahead.size_approximate, Some(false));

    // Missing directory degrades every status field to None rather than erroring.
    std::fs::remove_dir_all(&rec.worktree_path).unwrap();
    let missing = ws.status(&rec);
    assert_eq!(missing.dirty, None);
    assert_eq!(missing.ahead, None);
    assert_eq!(missing.behind, None);
    assert_eq!(missing.size_bytes, None);
    assert_eq!(missing.size_approximate, None);
}

// ---------------------------------------------------------------------------------------------
// Start from origin
// ---------------------------------------------------------------------------------------------

fn origin_req(repo: &Path, wf: &str) -> CreateRequest {
    CreateRequest {
        start_from_origin: true,
        ..req(repo, wf, "HEAD")
    }
}

/// A local bare `origin` one commit ahead of local `main`, with no remote-tracking ref yet.
fn with_origin_ahead(fx: &Fx) -> String {
    let origin = fx.base.join("origin.git");
    git(
        &fx.base,
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    git(
        &fx.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    write(&fx.repo, "ahead.txt", "ahead\n");
    let ahead = commit_all(&fx.repo, "ahead");
    git(&fx.repo, &["push", "-q", "origin", "main"]);
    git(&fx.repo, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&fx.repo, &["update-ref", "-d", "refs/remotes/origin/main"]);
    ahead
}

#[test]
fn start_from_origin_fetches_and_starts_from_the_remote_default() {
    let fx = Fx::new();
    let ahead = with_origin_ahead(&fx);
    let ws = fx.workspace();
    let rec = ws.create(&origin_req(&fx.repo, "fresh")).unwrap();
    assert!(rec.started_from_origin);
    assert_eq!(rec.resolved_base_oid, ahead);
    assert_eq!(rec.resolved_base_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(rec.branch.as_deref(), Some("refs/heads/tamma/fresh"));
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), ahead);
    assert_eq!(
        git(&fx.repo, &["rev-parse", "refs/remotes/origin/main"]),
        ahead
    );
}

#[test]
fn start_from_origin_with_a_requested_base() {
    // The flag is the caller's decision: with a reachable origin it wins over `base_ref`.
    let fx = Fx::new();
    let first = git(&fx.repo, &["rev-parse", "HEAD"]);
    write(&fx.repo, "second.txt", "second\n");
    commit_all(&fx.repo, "second");
    let ahead = with_origin_ahead(&fx);
    let ws = fx.workspace();
    let rec = ws
        .create(&CreateRequest {
            start_from_origin: true,
            ..req(&fx.repo, "flagged", &first)
        })
        .unwrap();
    assert!(rec.started_from_origin);
    assert_eq!(rec.resolved_base_oid, ahead);
    assert_eq!(rec.requested_base_ref, first);

    // Without the flag the requested base is used as is.
    let rec = ws.create(&req(&fx.repo, "chosen", &first)).unwrap();
    assert!(!rec.started_from_origin);
    assert_eq!(rec.resolved_base_oid, first);

    // When origin cannot be reached, the requested base (not HEAD) is the fallback.
    git(
        &fx.repo,
        &[
            "remote",
            "set-url",
            "origin",
            fx.base.join("gone.git").to_str().unwrap(),
        ],
    );
    let rec = ws
        .create(&CreateRequest {
            start_from_origin: true,
            ..req(&fx.repo, "fallback", &first)
        })
        .unwrap();
    assert!(!rec.started_from_origin);
    assert_eq!(rec.resolved_base_oid, first);
}

#[test]
fn start_from_origin_falls_back_to_the_local_base() {
    // No remote at all.
    let fx = Fx::new();
    let ws = fx.workspace();
    let local = git(&fx.repo, &["rev-parse", "HEAD"]);
    let rec = ws.create(&origin_req(&fx.repo, "no-remote")).unwrap();
    assert!(!rec.started_from_origin);
    assert_eq!(rec.resolved_base_oid, local);

    // A remote whose fetch fails.
    let missing = fx.base.join("missing.git");
    git(
        &fx.repo,
        &["remote", "add", "origin", missing.to_str().unwrap()],
    );
    let rec = ws.create(&origin_req(&fx.repo, "bad-remote")).unwrap();
    assert!(!rec.started_from_origin);
    assert_eq!(rec.resolved_base_oid, local);
}

#[test]
fn stacked_work_keeps_its_parents_local_base() {
    let fx = Fx::new();
    with_origin_ahead(&fx);
    let ws = fx.workspace();
    let parent = ws.create(&req(&fx.repo, "parent", "HEAD")).unwrap();
    write(&parent.worktree_path, "parent.txt", "parent\n");
    let parent_tip = commit_all(&parent.worktree_path, "parent work");
    let child = ws
        .create(&origin_req(&parent.worktree_path, "child"))
        .unwrap();
    assert!(!child.started_from_origin);
    assert_eq!(child.resolved_base_oid, parent_tip);
}

#[test]
fn prune_still_removes_branches_with_the_old_prefix() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "old", "HEAD");
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "old", "implement-g1")
        .unwrap();
    write(&rec.worktree_path, "reviewed.txt", "reviewed");
    let head = ws
        .checkpoint_end(&cp.checkpoint_id)
        .unwrap()
        .after
        .unwrap()
        .commit;
    git(&rec.worktree_path, &["reset", "--mixed", &head]);
    git(&fx.repo, &["merge", "--ff-only", &head]);
    drop(ws);

    // Recast the record as one an older version made under `tamma/wf/`.
    git(
        &rec.worktree_path,
        &["branch", "-m", "tamma/old", "tamma/wf/old"],
    );
    let registry = fx.base.join("home/worktrees/registry.json");
    let raw = std::fs::read_to_string(&registry).unwrap();
    std::fs::write(
        &registry,
        raw.replace("refs/heads/tamma/old", "refs/heads/tamma/wf/old"),
    )
    .unwrap();

    let ws = fx.workspace();
    assert_eq!(
        ws.get(&rec.worktree_id).unwrap().branch.as_deref(),
        Some("refs/heads/tamma/wf/old")
    );
    // While the main checkout itself is on a managed branch, old prefix or new, prune does
    // nothing.
    for managed in ["tamma/wf/elsewhere", "tamma/elsewhere"] {
        git(&fx.repo, &["checkout", "-q", "-b", managed]);
        ws.prune_merged(&fx.repo).unwrap();
        assert!(rec.worktree_path.exists(), "pruned while on {managed}");
        git(&fx.repo, &["checkout", "-q", "main"]);
        git(&fx.repo, &["branch", "-q", "-D", managed]);
    }
    ws.prune_merged(&fx.repo).unwrap();
    assert!(!rec.worktree_path.exists());
    assert!(git(&fx.repo, &["branch", "--list", "tamma/wf/*"]).is_empty());
}

#[test]
fn original_checkout_resolves_for_active_worktrees_and_fails_closed() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let state_root = fx.base.join("home");
    let rec = ws
        .create(&CreateRequest {
            repo_path: fx.repo.clone(),
            workflow_id: "orig-1".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let canonical_repo = tamma_core::paths::canonicalize(&fx.repo).unwrap();

    // Active managed worktree resolves its canonical original checkout.
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&state_root)),
        Some(canonical_repo.clone())
    );
    assert_eq!(
        ws.original_checkout_for_path(&rec.worktree_path, Some(&state_root)),
        Some(canonical_repo.clone())
    );
    // An in-place checkout (not a managed worktree) returns None.
    assert_eq!(
        ws.original_checkout_for_path(&fx.repo, Some(&state_root)),
        None
    );
    // Unknown worktree id fails closed.
    assert_eq!(ws.original_checkout("unknown-id", Some(&state_root)), None);

    // If the original checkout sits inside state_root, fail closed.
    let parent_as_state = fx.base.clone();
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&parent_as_state)),
        None
    );
    // If state_root sits inside the original checkout, fail closed.
    let state_inside_repo = fx.repo.join(".tamma-state");
    std::fs::create_dir_all(&state_inside_repo).unwrap();
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&state_inside_repo)),
        None
    );
    std::fs::remove_dir(&state_inside_repo).unwrap();

    // A stacked worktree created from another managed worktree still resolves the original
    // main checkout (never the parent worktree inside state_root).
    let stacked = ws
        .create(&CreateRequest {
            repo_path: rec.worktree_path.clone(),
            workflow_id: "orig-stacked".into(),
            base_ref: "HEAD".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    assert_eq!(
        ws.original_checkout(&stacked.worktree_id, Some(&state_root)),
        Some(canonical_repo)
    );
}

#[cfg(unix)]
#[test]
fn original_checkout_rejects_post_registration_symlink_and_directory_swap() {
    use std::os::unix::fs::symlink;

    // 1. Replacing the recorded common dir (`.git`) with a symlink to another repo's `.git`
    //    must fail closed before querying Git.
    let fx = Fx::new();
    let ws = fx.workspace();
    let state_root = fx.base.join("home");
    let rec = fx.create(&ws, "pin-common-symlink", "main");
    let canonical_repo = tamma_core::paths::canonicalize(&fx.repo).unwrap();
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&state_root)),
        Some(canonical_repo.clone())
    );

    let other = fx.base.join("other-repo");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    git(&other, &["config", "user.name", "Tamma Test"]);
    git(&other, &["config", "user.email", "test@tamma.local"]);
    write(&other, "secret.txt", "other\n");
    commit_all(&other, "other-init");

    let moved_git = fx.base.join("moved-git");
    std::fs::rename(fx.repo.join(".git"), &moved_git).unwrap();
    symlink(other.join(".git"), fx.repo.join(".git")).unwrap();
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&state_root)),
        None,
        "replacing common_dir with a symlink to another repo must fail closed"
    );
    std::fs::remove_file(fx.repo.join(".git")).unwrap();
    std::fs::rename(&moved_git, fx.repo.join(".git")).unwrap();
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&state_root)),
        Some(canonical_repo)
    );

    // 2. Replacing the original checkout directory with a symlink to another repo must fail closed.
    let moved_repo = fx.base.join("moved-repo");
    std::fs::rename(&fx.repo, &moved_repo).unwrap();
    symlink(&other, &fx.repo).unwrap();
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&state_root)),
        None,
        "replacing original checkout with a symlink must fail closed"
    );
    std::fs::remove_file(&fx.repo).unwrap();

    // 3. Creating a brand-new repo at the exact same path fails closed via dev/ino pin mismatch.
    std::fs::create_dir_all(&fx.repo).unwrap();
    git(&fx.repo, &["init", "-q", "-b", "main"]);
    git(&fx.repo, &["config", "user.name", "Tamma Test"]);
    git(&fx.repo, &["config", "user.email", "test@tamma.local"]);
    write(&fx.repo, "impostor.txt", "impostor\n");
    commit_all(&fx.repo, "impostor");
    assert_eq!(
        ws.original_checkout(&rec.worktree_id, Some(&state_root)),
        None,
        "swapping original checkout for a new directory at the same path must fail closed"
    );
}

#[path = "workspace/recovery.rs"]
mod recovery;

#[path = "workspace/checkpoint_lifecycle.rs"]
mod checkpoint_lifecycle;

#[path = "workspace/checkout_recovery.rs"]
mod checkout_recovery;

#[path = "workspace/git_inputs.rs"]
mod git_inputs;

#[cfg(unix)]
#[path = "workspace/git_failure.rs"]
mod git_failure;
