//! `git init` for a folder the person asked to make a repository: only that folder, never one
//! inside a repository or one with a `.git`, and never with a template or hook.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::init::{check_folder, head_branch, init_repository, InitError};
use tamma_git::Git;

fn base() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::Builder::new().prefix("tgi").tempdir().unwrap();
    let real = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    (tmp, real)
}

fn folder(base: &Path, name: &str) -> PathBuf {
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn plain_git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

#[test]
fn a_plain_folder_becomes_a_repository_with_nothing_else_in_it() {
    let git = Git::system().unwrap();
    let (_tmp, base) = base();
    let dir = folder(&base, "app");
    std::fs::write(dir.join("notes.txt"), "mine\n").unwrap();
    // A template with a hook, from the environment: never copied in.
    let template = folder(&base, "template");
    std::fs::create_dir_all(template.join("hooks")).unwrap();
    std::fs::write(template.join("hooks/pre-commit"), "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::write(template.join("planted"), "x").unwrap();
    std::env::set_var("GIT_TEMPLATE_DIR", &template);

    init_repository(&git, &dir).unwrap();

    assert!(dir.join(".git").is_dir());
    assert!(!dir.join(".git/hooks/pre-commit").exists());
    assert!(!dir.join(".git/planted").exists());
    // Only the repository: the person's file is untouched, nothing is added or committed.
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let mut names = names;
    names.sort();
    assert_eq!(names, vec![".git", "notes.txt"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.txt")).unwrap(),
        "mine\n"
    );
    assert!(git.head(&dir).unwrap().is_none(), "no commit");
    assert!(head_branch(&git, &dir).is_some());
    // A second request finds the repository and leaves it alone.
    assert_eq!(init_repository(&git, &dir), Err(InitError::AlreadyGit));
}

#[test]
fn refuses_a_repository_its_subfolders_and_a_dot_git_of_any_kind() {
    let git = Git::system().unwrap();
    let (_tmp, base) = base();
    let repo = folder(&base, "repo");
    plain_git(&repo, &["init", "-q"]);
    assert_eq!(check_folder(&git, &repo), Err(InitError::AlreadyGit));
    let sub = folder(&repo, "sub");
    assert_eq!(
        init_repository(&git, &sub),
        Err(InitError::InsideRepository)
    );
    assert!(!sub.join(".git").exists());
    let deeper = folder(&repo, "a/b");
    assert_eq!(
        check_folder(&git, &deeper),
        Err(InitError::InsideRepository)
    );
    // A `.git` folder itself (it looks like a bare repository), and a folder inside one.
    assert_eq!(
        check_folder(&git, &repo.join(".git")),
        Err(InitError::AlreadyGit)
    );
    assert_eq!(
        check_folder(&git, &repo.join(".git/refs")),
        Err(InitError::InsideRepository)
    );

    // A `.git` file (a linked worktree's), and a broken `.git` link: never touched.
    let file = folder(&base, "with-file");
    std::fs::write(file.join(".git"), "gitdir: /nowhere\n").unwrap();
    assert_eq!(init_repository(&git, &file), Err(InitError::AlreadyGit));
    assert_eq!(
        std::fs::read_to_string(file.join(".git")).unwrap(),
        "gitdir: /nowhere\n"
    );
    #[cfg(unix)]
    {
        let link = folder(&base, "with-link");
        std::os::unix::fs::symlink("/nowhere/at/all", link.join(".git")).unwrap();
        assert_eq!(init_repository(&git, &link), Err(InitError::AlreadyGit));
    }
    // A bare repository.
    let bare = folder(&base, "bare");
    plain_git(&bare, &["init", "-q", "--bare"]);
    assert_eq!(check_folder(&git, &bare), Err(InitError::AlreadyGit));
}

#[test]
fn refuses_anything_but_an_existing_folder_by_its_real_path() {
    let git = Git::system().unwrap();
    let (_tmp, base) = base();
    let dir = folder(&base, "app");
    assert_eq!(
        check_folder(&git, &base.join("missing")),
        Err(InitError::NotAFolder)
    );
    let file = base.join("file.txt");
    std::fs::write(&file, "x").unwrap();
    assert_eq!(check_folder(&git, &file), Err(InitError::NotAFolder));
    assert_eq!(
        check_folder(&git, Path::new("relative/app")),
        Err(InitError::NotAFolder)
    );
    assert_eq!(
        check_folder(&git, &dir.join("..").join("app")),
        Err(InitError::NotAFolder)
    );
    #[cfg(unix)]
    {
        let link = base.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert_eq!(init_repository(&git, &link), Err(InitError::NotAFolder));
        assert!(!dir.join(".git").exists());
    }
    // Stable codes for each refusal.
    for (e, code) in [
        (InitError::AlreadyGit, "PROJECT.ALREADY_GIT"),
        (InitError::InsideRepository, "PROJECT.INSIDE_REPOSITORY"),
        (InitError::NotAFolder, "PROJECT.FOLDER_REFUSED"),
        (InitError::GitUnavailable, "GIT.NOT_FOUND"),
        (InitError::Failed, "PROJECT.GIT_INIT_FAILED"),
    ] {
        assert_eq!(e.code(), code);
        assert!(!e.to_string().contains('/'), "{e}");
    }
}
