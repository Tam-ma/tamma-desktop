//! What removing a checkout would take with it, and a removal decided on that.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tamma_git::{
    CheckoutMode, CreateRequest, GitError, TestHook, Workspace, WorkspaceConfig, WorktreeRecord,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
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

fn write(dir: &Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

fn commit(dir: &Path, msg: &str) -> String {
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
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "core.autocrlf", "false"],
            &["config", "user.name", "Test"],
            &["config", "user.email", "test@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&repo, args);
        }
        write(&repo, "README.md", "hello\n");
        write(
            &repo,
            ".gitignore",
            ".env\nnode_modules/\ndist/\ntarget/\nnotes/\n",
        );
        write(&repo, "package.json", "{}\n");
        commit(&repo, "init");
        Fx {
            _tmp: tmp,
            base,
            repo,
        }
    }

    fn workspace(&self, hook: Option<TestHook>) -> Workspace {
        let mut config = WorkspaceConfig::new(self.base.join("home/worktrees"));
        config.before_seen_check = hook;
        Workspace::open(config).unwrap()
    }

    fn create(&self, ws: &Workspace) -> WorktreeRecord {
        ws.create(&CreateRequest {
            repo_path: self.repo.clone(),
            workflow_id: "wf-1".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap()
    }
}

fn names(ignored: &[PathBuf]) -> Vec<String> {
    ignored.iter().map(|p| p.display().to_string()).collect()
}

#[test]
fn a_fresh_checkout_holds_nothing_unsaved() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    assert!(ws.unsaved(&rec).is_none(), "{:?}", ws.unsaved(&rec));
}

#[test]
fn changed_and_new_files_are_counted() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    write(&rec.worktree_path, "README.md", "changed\n");
    write(&rec.worktree_path, "new/a.txt", "a\n");
    write(&rec.worktree_path, "new/b.txt", "b\n");
    assert_eq!(ws.unsaved(&rec).files, 3);
}

/// `git status` shows no change in a file Git was told to skip.
#[test]
fn a_file_git_was_told_to_skip_counts() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    git(
        &rec.worktree_path,
        &["update-index", "--assume-unchanged", "README.md"],
    );
    write(&rec.worktree_path, "README.md", "changed\n");
    assert_eq!(git(&rec.worktree_path, &["status", "--porcelain"]), "");
    assert_eq!(ws.unsaved(&rec).files, 1);
}

#[test]
fn commits_count_until_another_branch_or_a_remote_has_them() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    write(&rec.worktree_path, "work.txt", "work\n");
    let tip = commit(&rec.worktree_path, "work");
    let seen = ws.unsaved(&rec);
    assert_eq!((seen.commits, seen.loose_commits), (1, 0));

    git(&fx.repo, &["update-ref", "refs/remotes/origin/work", &tip]);
    assert!(ws.unsaved(&rec).is_none(), "pushed");
    git(&fx.repo, &["update-ref", "-d", "refs/remotes/origin/work"]);
    assert_eq!(ws.unsaved(&rec).commits, 1);
    git(&fx.repo, &["branch", "other", &tip]);
    assert!(ws.unsaved(&rec).is_none(), "on another branch");
}

#[test]
fn a_commit_on_no_branch_is_named_as_lost() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    git(&rec.worktree_path, &["switch", "-q", "--detach"]);
    write(&rec.worktree_path, "work.txt", "work\n");
    commit(&rec.worktree_path, "work");
    let seen = ws.unsaved(&rec);
    assert_eq!((seen.commits, seen.loose_commits), (1, 1));
}

#[test]
fn ignored_files_count_unless_a_build_makes_them_again() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    let at = &rec.worktree_path;
    write(at, "node_modules/pkg/index.js", "x\n");
    write(at, "node_modules/pkg/.env", "came with it\n");
    write(at, "dist/app.js", "x\n");
    assert!(ws.unsaved(&rec).is_none(), "{:?}", ws.unsaved(&rec));

    write(at, "notes/idea.md", "x\n");
    write(at, ".env", "KEY=\n");
    write(at, "dist/config/.env", "KEY=\n");
    // No `Cargo.toml` beside it: nothing says a build makes it.
    write(at, "target/kept.txt", "x\n");
    let mut found = names(&ws.unsaved(&rec).ignored);
    let secrets: Vec<String> = found.drain(..2).collect();
    assert_eq!(secrets.join(" "), ".env dist/config/.env");
    assert_eq!(found, ["notes", "target"]);
}

#[test]
fn a_repository_in_a_build_folder_counts() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    let nested = rec.worktree_path.join("dist/pages");
    std::fs::create_dir_all(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    assert_eq!(ws.unsaved(&rec).repositories, 1);
}

#[test]
fn a_checkout_that_cannot_be_read_counts_as_unsaved() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    std::fs::write(rec.worktree_path.join(".git"), "gitdir: /nowhere\n").unwrap();
    let seen = ws.unsaved(&rec);
    assert!(seen.unreadable && !seen.is_none());
}

/// Decided on a checkout with nothing unsaved; a file appears before the removal.
#[test]
fn a_change_after_the_decision_stops_the_removal() {
    let fx = Fx::new();
    let at = Arc::new(std::sync::Mutex::new(None::<PathBuf>));
    let there = at.clone();
    let ws = fx.workspace(Some(TestHook(Arc::new(move || {
        if let Some(at) = there.lock().unwrap().take() {
            std::fs::write(at.join(".env"), "KEY=\n").unwrap();
        }
    }))));
    let rec = fx.create(&ws);
    let seen = ws.unsaved(&rec);
    assert!(seen.is_none());
    *at.lock().unwrap() = Some(rec.worktree_path.clone());
    let err = ws.remove_seen(&rec.worktree_id, &seen, None).unwrap_err();
    assert!(matches!(err, GitError::ChangedSince), "{err:?}");
    assert!(rec.worktree_path.join(".env").exists());

    // Decided again with the file named: it may go.
    let seen = ws.unsaved(&rec);
    ws.remove_seen(&rec.worktree_id, &seen, None).unwrap();
    assert!(!rec.worktree_path.exists());
}

#[test]
fn a_decided_removal_keeps_the_branch_and_the_checkpoints() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "wf-1", "turn-1")
        .unwrap();
    write(&rec.worktree_path, "draft.txt", "draft\n");
    let cp = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    let seen = ws.unsaved(&rec);
    let out = ws.remove_seen(&rec.worktree_id, &seen, None).unwrap();
    assert!(!rec.worktree_path.exists());
    assert_eq!(
        out.branch_retained,
        rec.branch
            .as_deref()
            .map(|b| b.trim_start_matches("refs/heads/").to_owned())
    );
    git(
        &fx.repo,
        &["rev-parse", "--verify", rec.branch.as_deref().unwrap()],
    );
    assert_eq!(ws.checkpoints(&rec.worktree_id).len(), 1);
    let saved = &cp.after.unwrap().commit;
    assert_eq!(
        git(&fx.repo, &["show", &format!("{saved}:draft.txt")]),
        "draft"
    );
}
