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

/// The names with `/` between folders, also on Windows.
fn names(ignored: &[PathBuf]) -> Vec<String> {
    let name = |p: &PathBuf| p.display().to_string().replace('\\', "/");
    ignored.iter().map(name).collect()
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

/// Same files in `git status`, other contents: the decision was about the earlier ones.
#[test]
fn a_further_edit_after_the_decision_stops_the_removal() {
    for (rel, before) in [
        ("README.md", "changed\n"),
        ("draft.txt", "draft\n"),
        (".env", "KEY=1\n"),
        ("notes/idea.md", "one\n"),
    ] {
        let fx = Fx::new();
        let at = Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let there = at.clone();
        let ws = fx.workspace(Some(TestHook(Arc::new(move || {
            if let Some(at) = there.lock().unwrap().take() {
                std::fs::write(at, "a further edit\n").unwrap();
            }
        }))));
        let rec = fx.create(&ws);
        write(&rec.worktree_path, rel, before);
        let seen = ws.unsaved(&rec);
        *at.lock().unwrap() = Some(rec.worktree_path.join(rel));
        let err = ws.remove_seen(&rec.worktree_id, &seen, None).unwrap_err();
        assert!(matches!(err, GitError::ChangedSince), "{rel}: {err:?}");
        assert_eq!(
            std::fs::read_to_string(rec.worktree_path.join(rel)).unwrap(),
            "a further edit\n"
        );
        assert_ne!(ws.unsaved(&rec).token(), seen.token(), "{rel}");
    }
}

#[test]
fn a_further_edit_in_a_copy_tamma_did_not_make_stops_its_removal() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    git(
        &fx.repo,
        &["worktree", "add", "-q", "-b", "mine", "../mine"],
    );
    let at = fx.base.join("mine");
    write(&at, "draft.txt", "draft\n");
    let seen = ws.unsaved_at(&at);
    write(&at, "draft.txt", "a further edit\n");
    let err = ws.remove_unmanaged(&fx.repo, &at, &seen).unwrap_err();
    assert!(matches!(err, GitError::ChangedSince), "{err:?}");
    assert!(at.join("draft.txt").exists());
}

/// Looking twice at the same thing gives the same answer, also with a repository in it.
#[test]
fn nothing_changed_is_the_same_state() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    let nested = rec.worktree_path.join("inner");
    std::fs::create_dir_all(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    write(&nested, "a.txt", "a\n");
    let seen = ws.unsaved(&rec);
    git(&nested, &["status"]);
    assert_eq!(ws.unsaved(&rec), seen);
    ws.remove_seen(&rec.worktree_id, &seen, None).unwrap();
    assert!(!rec.worktree_path.exists());
}

#[test]
fn a_copy_that_cannot_be_read_is_never_removed() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    write(&rec.worktree_path, "draft.txt", "draft\n");
    // Its index is broken: `git worktree remove --force` would still take it.
    let index = git(&rec.worktree_path, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(Path::new(&index).join("index"), "broken").unwrap();
    let seen = ws.unsaved(&rec);
    assert!(seen.unreadable);
    let err = ws.remove_seen(&rec.worktree_id, &seen, None).unwrap_err();
    assert!(matches!(err, GitError::ChangedSince), "{err:?}");
    assert!(rec.worktree_path.join("draft.txt").exists());
}

/// What the system puts in every folder it shows is nobody's work.
#[test]
fn files_the_system_leaves_do_not_count() {
    for ignored in [false, true] {
        let fx = Fx::new();
        let ws = fx.workspace(None);
        if ignored {
            write(&fx.repo, ".gitignore", ".DS_Store\nThumbs.db\n");
            commit(&fx.repo, "ignore");
        }
        let rec = fx.create(&ws);
        write(&rec.worktree_path, ".DS_Store", "x");
        write(&rec.worktree_path, "docs/Thumbs.db", "x");
        let seen = ws.unsaved(&rec);
        assert!(seen.is_none(), "{seen:?}");
        ws.remove_seen(&rec.worktree_id, &seen, None).unwrap();
        assert!(!rec.worktree_path.exists());

        git(
            &fx.repo,
            &["worktree", "add", "-q", "-b", "mine", "../mine"],
        );
        let at = fx.base.join("mine");
        write(&at, ".DS_Store", "x");
        ws.remove_unmanaged(&fx.repo, &at, &ws.unsaved_at(&at))
            .unwrap();
        assert!(!at.exists());
    }
}

/// Left behind by a reset on no branch: only this checkout's record still names it.
#[test]
fn a_commit_only_the_record_names_counts() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    let at = &rec.worktree_path;
    // One replaced on the run's branch stays in that branch's own record.
    write(at, "work.txt", "work\n");
    commit(at, "work");
    git(
        at,
        &["commit", "-q", "--amend", "--no-verify", "-m", "better"],
    );
    git(at, &["reset", "-q", "--hard", "HEAD~1"]);
    assert!(ws.unsaved(&rec).is_none(), "{:?}", ws.unsaved(&rec));

    git(at, &["switch", "-q", "--detach"]);
    write(at, "loose.txt", "loose\n");
    commit(at, "loose");
    git(at, &["reset", "-q", "--hard", "HEAD~1"]);
    let seen = ws.unsaved(&rec);
    assert_eq!((seen.files, seen.commits, seen.loose_commits), (0, 1, 1));
}

/// `git rebase --autostash` that stopped keeps the changes outside every branch and stash.
#[test]
fn changes_a_rebase_put_aside_count() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    let at = &rec.worktree_path;
    write(at, "work.txt", "work\n");
    commit(at, "work");
    git(
        &fx.repo,
        &["branch", "kept", rec.branch.as_deref().unwrap()],
    );
    write(at, "README.md", "changed\n");
    let stopped = Command::new("git")
        .current_dir(at)
        .args(["rebase", "-q", "--autostash", "--exec", "false", "HEAD~1"])
        .output()
        .unwrap();
    assert!(!stopped.status.success());
    let seen = ws.unsaved(&rec);
    assert_eq!(seen.files, 0, "{seen:?}");
    assert!(seen.loose_commits > 0, "{seen:?}");
}

#[test]
fn an_answer_names_only_the_first_ignored_files() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    write(&fx.repo, ".gitignore", "*.log\n.env\n");
    commit(&fx.repo, "ignore");
    let rec = fx.create(&ws);
    for n in 0..150 {
        write(&rec.worktree_path, &format!("{n:03}.log"), "x\n");
    }
    write(&rec.worktree_path, ".env", "KEY=\n");
    let seen = ws.unsaved(&rec);
    assert_eq!(seen.ignored.len(), 151);
    let named = seen.named_ignored();
    assert_eq!(
        (named.len(), named[0].as_str()),
        (tamma_git::MAX_NAMED, ".env")
    );
}

/// A rebase that was given up, or that squashed, leaves copies of the branch's commits in the
/// checkout's own record. They hold nothing the branch doesn't.
#[test]
fn copies_a_rebase_left_do_not_count() {
    for squash in [false, true] {
        let fx = Fx::new();
        let ws = fx.workspace(None);
        let rec = fx.create(&ws);
        let at = &rec.worktree_path;
        for name in ["a", "b"] {
            write(at, &format!("{name}.txt"), &format!("{name}\n"));
            commit(at, name);
        }
        // Something new to rebase onto.
        write(&fx.repo, "other.txt", "other\n");
        commit(&fx.repo, "other");
        let todo = if squash {
            "sed -i.bak '2s/^pick/squash/'"
        } else {
            "sed -i.bak '1a\\\nexec false\n'"
        };
        let out = Command::new("git")
            .current_dir(at)
            .args(["rebase", "-q", "-i", "main"])
            .env("GIT_SEQUENCE_EDITOR", todo)
            .env("GIT_EDITOR", "true")
            .output()
            .unwrap();
        assert_eq!(out.status.success(), squash, "{out:?}");
        if !squash {
            git(at, &["rebase", "--abort"]);
        }
        let record = git(at, &["reflog", "show", "--format=%H", "HEAD"]);
        let copied = record
            .lines()
            .any(|oid| git(at, &["for-each-ref", "--contains", oid]).is_empty());
        assert!(copied, "the rebase left a copy");
        let seen = ws.unsaved(&rec);
        assert_eq!(
            (seen.files, seen.loose_commits),
            (0, 0),
            "{squash}: {seen:?}"
        );

        // A change that is nowhere else still counts beside them.
        git(at, &["switch", "-q", "--detach"]);
        write(at, "loose.txt", "loose\n");
        commit(at, "loose");
        git(at, &["reset", "-q", "--hard", "HEAD~1"]);
        assert_eq!(ws.unsaved(&rec).loose_commits, 1, "{squash}");
    }
}

/// The files the system leaves go right before the checkout does, never when it stays.
#[test]
fn a_refused_removal_takes_nothing() {
    let fx = Fx::new();
    let ws = fx.workspace(None);
    let rec = fx.create(&ws);
    let seen = ws.unsaved(&rec);
    write(&rec.worktree_path, ".DS_Store", "x");
    write(&rec.worktree_path, "draft.txt", "draft\n");
    ws.remove_seen(&rec.worktree_id, &seen, None).unwrap_err();
    ws.remove_checkout_only(&rec.worktree_id).unwrap_err();
    assert!(rec.worktree_path.join(".DS_Store").exists());
}
