//! A turn's own folder in the real layout, under Tamma's state folder (`set_state_root` is
//! process-wide, so this runs in a binary of its own): the Orchestrator chat of a project
//! outside Git (`<state>/workflows/orc-chat/<project>`, with `<state>/workflows/runs/<id>/tmp`
//! as its per-turn scratch) and a delegated `scratch` thread (`<state>/threads/scratch/<id>`).
//! A read in that folder runs at the default dial, as in a checkout; the state floor still
//! holds for every other folder under the state root, another project's chat folder included.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::LazyLock;

use serde_json::json;
use tamma_decide::env_floor;
use tamma_providers::approvals::{Baseline, ReadPolicy};
use tamma_providers::driver::ApprovalRequest;

static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap().keep();
    let root = tamma_core::paths::canonicalize(&dir).unwrap();
    std::fs::write(root.join("tamma.db"), "sqlite").unwrap();
    env_floor::set_state_root(&root);
    root
});

fn bash(command: String) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "own-folder".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": command }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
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
    for outside in [
        format!("cat {}", sh(&other.join("notes.md"))),
        "cat ../other-5e6f7a8b/notes.md".to_owned(),
        format!("cat {}", sh(&STATE.join("tamma.db"))),
    ] {
        assert!(
            matches!(at(outside), Baseline::Ask(_)),
            "a read of another folder under the state root asks"
        );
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
