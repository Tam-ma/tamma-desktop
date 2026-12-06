//! A project folder without Git has no Git features: Tamma never makes a repository in it,
//! chat with it needs no Git identity, and a coding run (which needs Git) is refused plainly
//! up front instead of failing halfway.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;

fn plain_folder() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let folder = tamma_core::paths::canonicalize(dir.path())
        .unwrap()
        .join("notes");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("todo.txt"), "x").unwrap();
    (dir, folder)
}

#[test]
fn a_coding_run_in_a_folder_without_git_is_refused_plainly() {
    let (h, _repo) = Harness::new().with_git();
    let wf = h.open();
    let (_dir, folder) = plain_folder();
    let e = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7", "project_id": "proj",
                "repo_path": folder, "test_command": ["cargo", "test"], "title": "Add greeting"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("PROJECT.NO_GIT"));
    assert!(e.message.contains("need Git"), "{}", e.message);
    assert!(!folder.join(".git").exists());
}

#[test]
fn chat_with_a_folder_without_git_needs_no_git_identity_and_makes_no_repository() {
    let (h, _repo) = Harness::new().with_git();
    let wf = h.open();
    let (_dir, folder) = plain_folder();
    let root = Some(("proj".to_owned(), folder.to_string_lossy().into_owned()));
    wf.orc_project_chat(
        json!({"project_id": "proj", "text": "What is in this folder?"}),
        "local:test",
        root,
    )
    .unwrap();
    assert!(!folder.join(".git").exists());
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
}
