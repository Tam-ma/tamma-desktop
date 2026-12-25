//! A turn's own folder in the real layout, under Tamma's state folder (`set_state_root` is
//! process-wide, so this runs in a binary of its own): the Orchestrator chat of a project
//! outside Git (`<state>/workflows/orc-chat/<project>-<hash8>`, with
//! `<state>/workflows/runs/<id>/tmp` as its per-turn scratch) and a delegated `scratch` thread
//! (`<state>/threads/scratch/<id>`). A read in that folder runs at the default dial, as in a
//! checkout; the state floor still holds for every other folder under the state root, another
//! project's chat folder and Tamma's database included, by whatever path or link it is read.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::LazyLock;

use serde_json::json;
use tamma_decide::env_floor;
use tamma_providers::approvals::{AskReason, Baseline, ReadPolicy};
use tamma_providers::driver::ApprovalRequest;

static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap().keep();
    let root = tamma_core::paths::canonicalize(&dir).unwrap();
    std::fs::write(root.join("tamma.db"), "sqlite").unwrap();
    env_floor::set_state_root(&root);
    root
});

fn tool(name: &str, input: serde_json::Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "own-folder".into(),
        tool_name: name.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

fn bash(command: String) -> ApprovalRequest {
    tool("Bash", json!({ "command": command }))
}

fn read(path: PathBuf) -> ApprovalRequest {
    tool("Read", json!({ "file_path": path }))
}

/// `path` as a command line spells it (with `/`).
fn sh(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// A folder under the state root with a `notes.md` in it.
fn folder(parts: &[&str]) -> PathBuf {
    let mut dir = STATE.clone();
    for part in parts {
        dir.push(part);
    }
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.md"), "x").unwrap();
    dir
}

#[test]
fn the_chat_reads_its_own_folder_and_its_scratch_but_not_another_projects_folder() {
    let chat = folder(&["workflows", "orc-chat", "proj-1a2b3c4d"]);
    let other = folder(&["workflows", "orc-chat", "other-5e6f7a8b"]);
    let scratch = folder(&["workflows", "runs", "orc-01", "tmp"]);
    // The chat's real policy: read-only, its per-turn temp folder as scratch.
    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: false,
        scratch_dir: Some(scratch.clone()),
        ..Default::default()
    };
    let at = |command: String| policy.baseline(Some(&chat), &bash(command));
    assert_eq!(
        at("cat notes.md".into()),
        Baseline::Run,
        "a read in its folder"
    );
    assert_eq!(at("ls".into()), Baseline::Run, "a listing of its folder");
    // Its scratch is already a managed temp folder under the state root.
    assert_eq!(
        at(format!("cat {}", sh(&scratch.join("notes.md")))),
        Baseline::Run,
        "a read in its scratch"
    );
    // Another folder under the state root, by its real path, by `..` out of the folder, or
    // through a link in it: each asks by the reason its real path asks by, and that reason is
    // the read's own (not the read-only step's, which any write would get too).
    let project = folder(&["workflows", "project"]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&project, chat.join("link")).unwrap();
        std::os::unix::fs::symlink(&other, chat.join("other")).unwrap();
        std::os::unix::fs::symlink(STATE.join("tamma.db"), chat.join("db")).unwrap();
    }
    let reason = |b: Baseline| match b {
        Baseline::Ask(Some(r)) => r,
        b => panic!("a read outside the folder runs or asks with no reason: {b:?}"),
    };
    let mut cases: Vec<(String, Vec<String>)> = vec![
        (
            sh(&project.join("notes.md")),
            vec!["../../project/notes.md".into(), "link/notes.md".into()],
        ),
        (
            sh(&other.join("notes.md")),
            vec!["../other-5e6f7a8b/notes.md".into(), "other/notes.md".into()],
        ),
        (sh(&STATE.join("tamma.db")), vec!["db".into()]),
    ];
    if cfg!(not(unix)) {
        for (_, spellings) in &mut cases {
            spellings.retain(|s| s.starts_with(".."));
        }
    }
    for (real, spellings) in cases {
        let by_cat = reason(at(format!("cat {real}")));
        let by_read = reason(policy.baseline(Some(&chat), &read(PathBuf::from(&real))));
        assert_ne!(by_cat, AskReason::ReadOnlyStep, "cat {real}");
        assert_ne!(by_read, AskReason::ReadOnlyStep, "Read {real}");
        for spelled in spellings {
            let by_cat_spelled = at(format!("cat {spelled}"));
            let by_read_spelled = policy.baseline(Some(&chat), &read(chat.join(&spelled)));
            // The same file by `..` asks by the real path's reason, and so does `cat` through a
            // link. `Read` through a link that leaves the folder is named as that escape, which
            // no dial runs; the access floor holds it too.
            let through_link = !spelled.starts_with("..");
            let by_read = if through_link {
                AskReason::OutsideCheckout
            } else {
                by_read
            };
            assert_eq!(
                by_cat_spelled,
                Baseline::Ask(Some(by_cat)),
                "cat {spelled}: {by_cat_spelled:?}"
            );
            assert_eq!(
                by_read_spelled,
                Baseline::Ask(Some(by_read)),
                "Read {spelled}: {by_read_spelled:?}"
            );
            let open = ReadPolicy {
                dial: 100,
                ..policy.clone()
            };
            assert!(
                matches!(
                    open.baseline(Some(&chat), &read(chat.join(&spelled))),
                    Baseline::Ask(_)
                ),
                "Read {spelled} at the highest dial"
            );
        }
    }
}

#[test]
fn a_scratch_thread_reads_its_own_folder_but_not_another_threads() {
    let thread = folder(&["threads", "scratch", "th-1"]);
    let other = folder(&["threads", "scratch", "th-2"]);
    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: Some(thread.clone()),
        ..Default::default()
    };
    let at = |command: String| policy.baseline(Some(&thread), &bash(command));
    assert_eq!(
        at("cat notes.md".into()),
        Baseline::Run,
        "a read in its folder"
    );
    assert!(
        matches!(
            at(format!("cat {}", sh(&other.join("notes.md")))),
            Baseline::Ask(_)
        ),
        "a read of another thread's folder asks"
    );
}
