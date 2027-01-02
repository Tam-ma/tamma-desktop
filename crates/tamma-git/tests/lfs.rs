//! Git LFS with the real `git-lfs`: a working copy Tamma makes holds the files' real content,
//! and a commit Tamma makes holds a correct pointer with the content stored, without a question.
//!
//! In CI a missing `git-lfs` fails these tests; elsewhere they say so and pass.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use tamma_git::hygiene::{commit_index, Hooks, Ran};
use tamma_git::nested::{stage, Stage};
use tamma_git::program_answers::{keep_in, State};
use tamma_git::runner::Git;
use tamma_git::{CheckoutMode, CreateRequest, Workspace, WorkspaceConfig};

/// The folder of the test's own run, whose environment holds only throwaway Git settings.
const INSIDE: &str = "TAMMA_LFS_TEST_FOLDER";

fn git_raw(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn git(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(git_raw(dir, args))
        .unwrap()
        .trim()
        .to_owned()
}

/// Content Git would change if it took it for text: every byte value, and line ends of both kinds.
fn content(seed: u8, len: usize) -> Vec<u8> {
    let mut bytes = b"one\r\ntwo\n\0".to_vec();
    bytes.extend((0..len).map(|i| (i % 256) as u8 ^ seed));
    bytes
}

fn oid(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn pointer(bytes: &[u8]) -> String {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
        oid(bytes),
        bytes.len()
    )
}

/// Runs the test called `name` again as its own process, where `git` (Tamma's and the test's)
/// reads no settings but the ones in a throwaway folder. In that process: the folder.
fn own_settings(name: &str) -> Option<PathBuf> {
    if let Some(folder) = std::env::var_os(INSIDE) {
        return Some(folder.into());
    }
    let found = Command::new("git").args(["lfs", "version"]).output();
    if !found.is_ok_and(|out| out.status.success()) {
        assert!(
            std::env::var_os("CI").is_none(),
            "git-lfs is not installed; this test must run in CI"
        );
        eprintln!("skipped: git-lfs is not installed");
        return None;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();
    let global = root.join("global");
    std::fs::write(
        &global,
        "[user]\n\tname = Test\n\temail = test@example.invalid\n[core]\n\tautocrlf = false\n",
    )
    .unwrap();
    let mut again = Command::new(std::env::current_exe().unwrap());
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("GIT_") {
            again.env_remove(key);
        }
    }
    let status = again
        .args(["--exact", name, "--nocapture"])
        .env(INSIDE, &root)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env_remove("XDG_CONFIG_HOME")
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .status()
        .unwrap();
    assert!(status.success());
    None
}

/// `install`: how the person set Git LFS up.
fn a_changed_file_keeps_its_content(root: &Path, install: &[&str]) {
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, install);
    git(&repo, &["lfs", "track", "*.bin"]);
    let first = content(0, 70_000);
    std::fs::write(repo.join("asset.bin"), &first).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    assert_eq!(
        String::from_utf8(git_raw(&repo, &["cat-file", "blob", "HEAD:asset.bin"])).unwrap(),
        pointer(&first)
    );

    keep_in(root.join("answers"));
    let ws = Workspace::open(WorkspaceConfig::new(root.join("state"))).unwrap();
    let working_copy = |name: &str, base: &str| {
        ws.create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: name.into(),
            base_ref: base.into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap()
        .worktree_path
    };
    let copy = working_copy("one", "main");
    let read = |dir: &Path| std::fs::read(dir.join("asset.bin")).unwrap();
    assert!(read(&copy) == first, "the working copy holds the content");

    let second = content(7, 90_001);
    std::fs::write(copy.join("asset.bin"), &second).unwrap();
    let tamma = Git::system().unwrap();
    stage(&tamma, &copy, None, Stage::All).unwrap();
    let empty_dir = ws.empty_hooks_dir().unwrap();
    let off = Hooks::Off {
        empty_dir: &empty_dir,
    };
    let Ran::Done(commit) = commit_index(&tamma, &copy, "two", off).unwrap() else {
        panic!("the commit failed");
    };

    let blob = format!("{commit}:asset.bin");
    assert_eq!(
        String::from_utf8(git_raw(&repo, &["cat-file", "blob", &blob])).unwrap(),
        pointer(&second)
    );
    let id = oid(&second);
    let stored = repo
        .join(".git/lfs/objects")
        .join(&id[..2])
        .join(&id[2..4])
        .join(&id);
    assert!(std::fs::read(stored).unwrap() == second, "it is stored");
    assert_eq!(git(&copy, &["status", "--porcelain"]), "");

    // Staging explicit paths through `stage_paths` (the commit tool's path) works with both
    // global and repo-local standard Git LFS settings too.
    let third = content(19, 80_003);
    std::fs::write(copy.join("asset.bin"), &third).unwrap();
    tamma_git::nested::stage_paths(&tamma, &copy, None, &["asset.bin".to_owned()]).unwrap();
    let Ran::Done(commit3) = commit_index(&tamma, &copy, "three", off).unwrap() else {
        panic!("the path-staged commit failed");
    };
    let blob3 = format!("{commit3}:asset.bin");
    assert_eq!(
        String::from_utf8(git_raw(&repo, &["cat-file", "blob", &blob3])).unwrap(),
        pointer(&third)
    );
    let next = working_copy("two", &commit3);
    assert!(read(&next) == third, "the next working copy holds it too");

    let standing = tamma.programs_standing(&copy).unwrap();
    assert_eq!(standing.state, State::None);
    assert!(!standing.waiting);
}

#[test]
fn with_the_persons_own_settings() {
    if let Some(root) = own_settings("with_the_persons_own_settings") {
        a_changed_file_keeps_its_content(&root, &["lfs", "install", "--skip-repo"]);
    }
}

#[test]
fn with_the_repositorys_settings() {
    if let Some(root) = own_settings("with_the_repositorys_settings") {
        a_changed_file_keeps_its_content(&root, &["lfs", "install", "--local"]);
    }
}
