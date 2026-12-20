//! `Workspace::create_with` with `inside`: a checkout is made only of a repository whose top
//! folder and Git directory are both inside the given folder, on the identity Git resolves.
//! Nothing is written in a repository outside it: no branch, no worktree entry.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::{
    CheckoutMode, CreateOptions, CreateRequest, GitError, TestHook, Workspace, WorkspaceConfig,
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
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn committed_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("f.txt"), "x\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--no-verify", "-m", "init"]);
}

struct Fx {
    _tmp: tempfile::TempDir,
    project: PathBuf,
    outside: PathBuf,
    ws: Workspace,
}

impl Fx {
    fn new() -> Fx {
        Fx::with_hook(|_, _| None)
    }

    /// A workspace whose checkouts run `hook(project, outside)` just before the repository
    /// lock (and the check made again under it).
    fn with_hook(hook: impl FnOnce(&Path, &Path) -> Option<TestHook>) -> Fx {
        Fx::with_hooks(hook, |_, _| None)
    }

    /// As [`Fx::with_hook`], and `add(project, outside)` runs just before `git worktree add`.
    fn with_hooks(
        hook: impl FnOnce(&Path, &Path) -> Option<TestHook>,
        add: impl FnOnce(&Path, &Path) -> Option<TestHook>,
    ) -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let project = base.join("project");
        let outside = base.join("outside");
        std::fs::create_dir_all(&project).unwrap();
        committed_repo(&outside);
        let mut config = WorkspaceConfig::new(base.join("worktrees"));
        config.before_locked_inside_check = hook(&project, &outside);
        config.before_worktree_add = add(&project, &outside);
        let ws = Workspace::open(config).unwrap();
        Fx {
            _tmp: tmp,
            project,
            outside,
            ws,
        }
    }

    fn create(&self, repo: &Path) -> tamma_git::Result<tamma_git::WorktreeRecord> {
        let req = CreateRequest {
            repo_path: repo.to_owned(),
            workflow_id: "t1".into(),
            base_ref: "HEAD".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        };
        self.ws.create_with(
            &req,
            CreateOptions {
                inside: Some(&self.project),
                ..CreateOptions::default()
            },
        )
    }

    /// The outside repository is untouched: no managed branch and no worktree entry.
    fn outside_untouched(&self) {
        assert_eq!(git(&self.outside, &["branch", "--list", "tamma/*"]), "");
        assert!(!self.outside.join(".git/worktrees").exists());
        assert!(self.ws.list(None).unwrap().is_empty());
    }
}

#[test]
fn a_repository_inside_the_folder_is_checked_out() {
    let fx = Fx::new();
    let api = fx.project.join("api");
    committed_repo(&api);
    let rec = fx.create(&api).unwrap();
    assert!(rec.worktree_path.join("f.txt").exists());
}

#[cfg(unix)]
#[test]
fn a_folder_that_is_a_link_to_a_repository_outside_is_refused() {
    let fx = Fx::new();
    let api = fx.project.join("api");
    std::os::unix::fs::symlink(&fx.outside, &api).unwrap();
    assert!(matches!(fx.create(&api), Err(GitError::UnsafePath(_))));
    fx.outside_untouched();
}

#[test]
fn a_git_file_pointing_at_a_repository_outside_is_refused() {
    let fx = Fx::new();
    let api = fx.project.join("api");
    std::fs::create_dir_all(&api).unwrap();
    // The folder is inside, but its Git directory is the outside repository's.
    let gitdir = fx.outside.join(".git");
    std::fs::write(
        api.join(".git"),
        format!("gitdir: {}\n", gitdir.to_string_lossy()),
    )
    .unwrap();
    git(&api, &["config", "core.worktree", &api.to_string_lossy()]);
    assert!(matches!(fx.create(&api), Err(GitError::UnsafePath(_))));
    fx.outside_untouched();
}

#[cfg(unix)]
#[test]
fn a_folder_swapped_for_a_link_after_the_first_check_is_refused_under_the_lock() {
    let fx = Fx::with_hook(|project, outside| {
        let (api, outside) = (project.join("api"), outside.to_owned());
        Some(TestHook(std::sync::Arc::new(move || {
            std::fs::remove_dir_all(&api).unwrap();
            std::os::unix::fs::symlink(&outside, &api).unwrap();
        })))
    });
    let api = fx.project.join("api");
    committed_repo(&api);
    assert!(matches!(fx.create(&api), Err(GitError::UnsafePath(_))));
    fx.outside_untouched();
}

/// `<project>/api/.git` becomes a `gitdir:` file naming the outside repository, so Git run in
/// `api` would now resolve to the outside repository.
fn swap_git_dir_for_a_file_to_outside(project: &Path, outside: &Path) -> TestHook {
    let (api, outside) = (project.join("api"), outside.to_owned());
    TestHook(std::sync::Arc::new(move || {
        std::fs::remove_dir_all(api.join(".git")).unwrap();
        let gitdir = outside.join(".git");
        std::fs::write(
            api.join(".git"),
            format!("gitdir: {}\n", gitdir.to_string_lossy()),
        )
        .unwrap();
    }))
}

#[test]
fn a_git_directory_swapped_for_a_file_to_outside_before_the_lock_is_refused_under_it() {
    // Under the lock the repository is discovered again; the identity Git now resolves is not
    // the one first checked.
    let fx = Fx::with_hook(|project, outside| {
        Some(swap_git_dir_for_a_file_to_outside(project, outside))
    });
    let api = fx.project.join("api");
    committed_repo(&api);
    let refused = fx.create(&api);
    assert!(
        matches!(refused, Err(GitError::UnsafePath(_))),
        "{refused:?}"
    );
    fx.outside_untouched();
}

#[test]
fn a_git_directory_swapped_for_a_file_to_outside_just_before_the_add_is_refused() {
    // Every Git call after the check is pinned to the checked Git directory and top folder,
    // whose on-disk identity is verified again just before `git worktree add`.
    let fx = Fx::with_hooks(
        |_, _| None,
        |project, outside| Some(swap_git_dir_for_a_file_to_outside(project, outside)),
    );
    let api = fx.project.join("api");
    committed_repo(&api);
    let refused = fx.create(&api);
    assert!(
        matches!(refused, Err(GitError::UnsafePath(_))),
        "{refused:?}"
    );
    fx.outside_untouched();
}

#[cfg(unix)]
#[test]
fn a_folder_swapped_for_a_link_just_before_the_add_is_refused() {
    let fx = Fx::with_hooks(
        |_, _| None,
        |project, outside| {
            let (api, outside) = (project.join("api"), outside.to_owned());
            Some(TestHook(std::sync::Arc::new(move || {
                std::fs::remove_dir_all(&api).unwrap();
                std::os::unix::fs::symlink(&outside, &api).unwrap();
            })))
        },
    );
    let api = fx.project.join("api");
    committed_repo(&api);
    let refused = fx.create(&api);
    assert!(
        matches!(refused, Err(GitError::UnsafePath(_))),
        "{refused:?}"
    );
    fx.outside_untouched();
}

#[test]
fn a_git_directory_swapped_for_one_whose_repository_is_outside_is_refused_under_the_lock() {
    // `.git` stays a folder (so every folder pinned under the lock exists), but it now names the
    // outside repository as its common directory: only discovering the repository again shows
    // that Git would write there.
    let fx = Fx::with_hook(|project, outside| {
        let (api, common) = (project.join("api"), outside.join(".git"));
        Some(TestHook(std::sync::Arc::new(move || {
            let dot_git = api.join(".git");
            std::fs::remove_dir_all(&dot_git).unwrap();
            std::fs::create_dir_all(&dot_git).unwrap();
            std::fs::write(dot_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            std::fs::write(
                dot_git.join("commondir"),
                format!("{}\n", common.to_string_lossy()),
            )
            .unwrap();
        })))
    });
    let api = fx.project.join("api");
    committed_repo(&api);
    let refused = fx.create(&api);
    assert!(
        matches!(refused, Err(GitError::UnsafePath(_))),
        "{refused:?}"
    );
    fx.outside_untouched();
}
