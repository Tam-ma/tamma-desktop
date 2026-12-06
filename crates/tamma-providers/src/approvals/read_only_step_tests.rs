//! [`ReadPolicy::read_only_step_answer`]: what the Orchestrator answers when a read-only step
//! is the only guard on a request.
use super::*;
use serde_json::json;

fn project() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(temp.path()).unwrap();
    let run = base.join("project");
    let scratch = base.join("scratch");
    std::fs::create_dir_all(run.join("src")).unwrap();
    std::fs::create_dir(&scratch).unwrap();
    std::fs::write(run.join("package.json"), r#"{"scripts":{"lint":"x"}}"#).unwrap();
    (temp, run, scratch)
}

fn request(tool: &str, input: serde_json::Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r".into(),
        tool_name: tool.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

#[test]
fn a_patch_into_the_temp_folder_is_allowed_and_one_into_the_project_is_refused() {
    let (_t, run, scratch) = project();
    let policy = ReadPolicy {
        scratch_dir: Some(scratch.clone()),
        ..Default::default()
    };
    let into_scratch = request(
        "apply_patch",
        json!({"changes":[{"path": scratch.join("a.mjs"), "kind": "add"}]}),
    );
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &into_scratch),
        Some(OrchestratorAnswer::ScratchWrite)
    );
    let into_project = request(
        "apply_patch",
        json!({"changes":[{"path": run.join("src/a.js"), "kind": "add"}]}),
    );
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &into_project),
        Some(OrchestratorAnswer::ProjectWrite)
    );
    let moved_into_project = request(
        "apply_patch",
        json!({"changes":[{"path": scratch.join("a.mjs"), "kind": {"type": "update", "move_path": run.join("src/a.js")}}]}),
    );
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &moved_into_project),
        Some(OrchestratorAnswer::ProjectWrite)
    );
    // A step that may edit needs no answer.
    let editing = ReadPolicy {
        worktree_edits: true,
        ..policy
    };
    assert_eq!(
        editing.read_only_step_answer(Some(&run), &into_scratch),
        None
    );
}

#[cfg(unix)]
#[test]
fn a_write_to_the_mounted_private_tmp_is_a_temp_folder_write() {
    let (_t, run, scratch) = project();
    let policy = ReadPolicy {
        scratch_dir: Some(scratch),
        sandbox_verified: true,
        private_tmp_mounted: true,
        ..Default::default()
    };
    let req = request(
        "Write",
        json!({"file_path": "/tmp/notes.md", "content": "x"}),
    );
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &req),
        Some(OrchestratorAnswer::ScratchWrite)
    );
}

#[test]
fn with_no_temp_folder_a_local_run_is_allowed_and_any_write_is_refused() {
    let (_t, run, _scratch) = project();
    let policy = ReadPolicy {
        sandbox_verified: true,
        ..Default::default()
    };
    let run_lint = request("Bash", json!({"command": "npm run lint"}));
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &run_lint),
        Some(OrchestratorAnswer::LocalRun)
    );
    let write = request("Bash", json!({"command": "printf x > out.txt"}));
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &write),
        Some(OrchestratorAnswer::ProjectWrite)
    );
}
