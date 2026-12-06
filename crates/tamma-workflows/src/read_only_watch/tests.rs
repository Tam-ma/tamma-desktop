#![allow(clippy::unwrap_used)]

use super::*;
use std::path::PathBuf;

/// A git checkout with one committed file, and the runner Tamma uses.
fn repo() -> (tempfile::TempDir, PathBuf, tamma_git::Git) {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let git = tamma_git::Git::system().unwrap();
    let run = |args: &[&str]| {
        git.cmd(&root).args(args).run().unwrap();
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.invalid"]);
    std::fs::write(root.join("README.md"), "# fixture\n").unwrap();
    std::fs::write(root.join(".gitignore"), "build/\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "start"]);
    (dir, root, git)
}

fn change(git: &tamma_git::Git, root: &Path, step: impl FnOnce()) -> Option<Change> {
    let before = Snapshot::take(git, root).unwrap();
    step();
    before.change_to(&Snapshot::take(git, root).unwrap())
}

#[test]
fn a_step_that_changes_nothing_records_nothing() {
    let (_d, root, git) = repo();
    // Already dirty before the step, and left as it was: not the step's change.
    std::fs::write(root.join("notes.txt"), "before\n").unwrap();
    assert_eq!(change(&git, &root, || {}), None);
    // Ignored output (dependencies, build folders) is not what git tracks.
    assert_eq!(
        change(&git, &root, || {
            std::fs::create_dir_all(root.join("build")).unwrap();
            std::fs::write(root.join("build/out.js"), "x").unwrap();
        }),
        None
    );
}

#[test]
fn new_edited_deleted_and_reverted_files_are_each_a_change() {
    let (_d, root, git) = repo();
    std::fs::write(root.join("notes.txt"), "before\n").unwrap();
    let c = change(&git, &root, || {
        std::fs::write(root.join("x.txt"), "new\n").unwrap();
        std::fs::write(root.join("notes.txt"), "edited\n").unwrap();
        std::fs::remove_file(root.join("README.md")).unwrap();
    })
    .unwrap();
    assert_eq!(c.paths, ["README.md", "notes.txt", "x.txt"]);
    assert_eq!((c.path_count, c.head_moved), (3, false));
    // A file dirty before the step that the step put back is a change too.
    let c = change(&git, &root, || {
        git.cmd(&root)
            .args(["checkout", "--", "README.md"])
            .run()
            .unwrap();
    })
    .unwrap();
    assert_eq!(c.paths, ["README.md"]);
}

#[test]
fn a_commit_moves_head_and_lists_no_path_once_committed() {
    let (_d, root, git) = repo();
    let c = change(&git, &root, || {
        git.cmd(&root)
            .args(["commit", "-q", "--allow-empty", "-m", "sneaky"])
            .run()
            .unwrap();
    })
    .unwrap();
    assert!(c.head_moved);
    assert!(c.paths.is_empty());
}

#[test]
fn paths_are_capped_and_redacted() {
    let (_d, root, git) = repo();
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let c = change(&git, &root, || {
        for i in 0..(MAX_PATHS + 5) {
            std::fs::write(root.join(format!("f{i:02}.txt")), "x").unwrap();
        }
        std::fs::write(root.join(format!("{token}.txt")), "x").unwrap();
    })
    .unwrap();
    assert_eq!(c.path_count, MAX_PATHS + 6);
    assert_eq!(c.paths.len(), MAX_PATHS);
    let c = change(&git, &root, || {
        std::fs::write(root.join(format!("{token}.txt")), "y").unwrap();
    })
    .unwrap();
    assert_eq!(c.paths.len(), 1);
    assert!(!c.paths[0].contains(&token), "{:?}", c.paths);
}

#[test]
fn a_large_file_is_compared_by_size_and_time() {
    let (_d, root, git) = repo();
    let big = root.join("big.bin");
    std::fs::write(&big, vec![0u8; MAX_HASHED_BYTES as usize + 1]).unwrap();
    let c = change(&git, &root, || {
        std::fs::write(&big, vec![1u8; MAX_HASHED_BYTES as usize + 2]).unwrap();
    })
    .unwrap();
    assert_eq!(c.paths, ["big.bin"]);
}

#[test]
fn a_folder_that_is_not_a_git_checkout_is_not_watched() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        Snapshot::take(&tamma_git::Git::system().unwrap(), dir.path()),
        None
    );
}

#[test]
fn the_brief_note_lists_each_step_its_paths_and_a_moved_head() {
    let dir = tempfile::tempdir().unwrap();
    let conn = crate::db::open(&dir.path().join("wf.db"), "2026-12-06T00:00:00Z").unwrap();
    assert_eq!(brief_note(&conn, "wf").unwrap(), None);
    let step = |stage| Step {
        workflow_id: "wf",
        project_id: "p",
        stage,
        dev_run_id: None,
    };
    record(
        &conn,
        step("research"),
        &Change {
            paths: vec!["a.txt".into(), "b.txt".into()],
            path_count: 30,
            head_moved: false,
        },
    )
    .unwrap();
    record(
        &conn,
        step("design"),
        &Change {
            paths: Vec::new(),
            path_count: 0,
            head_moved: true,
        },
    )
    .unwrap();
    record(
        &conn,
        step("verify"),
        &Change {
            paths: vec!["c.txt".into()],
            path_count: 1,
            head_moved: true,
        },
    )
    .unwrap();
    // Another run's changes are not this run's.
    record(
        &conn,
        Step {
            workflow_id: "other",
            ..step("research")
        },
        &Change {
            paths: vec!["z.txt".into()],
            path_count: 1,
            head_moved: false,
        },
    )
    .unwrap();
    let note = brief_note(&conn, "wf").unwrap().unwrap();
    assert!(note.starts_with(NOTE_HEADING), "{note}");
    assert!(
        note.ends_with(
            "- research: a.txt, b.txt (and 28 more)\n\
             - design: the branch's last commit moved\n\
             - verify: c.txt; the branch's last commit moved"
        ),
        "{note}"
    );
    assert!(!note.contains("z.txt"));
}
