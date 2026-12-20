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

/// Claude's `NotebookEdit` names its file `notebook_path`: a notebook in the temp folder is a
/// temp folder write, one in the project a project write. (Sonnet review of 263d967b.)
#[test]
fn a_notebook_edit_is_judged_by_its_notebook_path() {
    let (_t, run, scratch) = project();
    let policy = ReadPolicy {
        scratch_dir: Some(scratch.clone()),
        ..Default::default()
    };
    let notebook = |path: PathBuf| ApprovalRequest {
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
        ..request(
            "NotebookEdit",
            json!({"notebook_path": path, "new_source": "x = 1", "cell_id": "a"}),
        )
    };
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &notebook(scratch.join("n.ipynb"))),
        Some(OrchestratorAnswer::ScratchWrite)
    );
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &notebook(run.join("src/n.ipynb"))),
        Some(OrchestratorAnswer::ProjectWrite)
    );
}

/// A shell line whose only effect is a write into the temp folder is a temp folder write; a
/// line that also runs something is a local run.
#[test]
fn a_shell_line_that_only_writes_into_the_temp_folder_is_a_temp_folder_write() {
    let (_t, run, scratch) = project();
    let policy = ReadPolicy {
        scratch_dir: Some(scratch.clone()),
        sandbox_verified: true,
        ..Default::default()
    };
    let answer = |command: &str| {
        policy.read_only_step_answer(Some(&run), &request("Bash", json!({"command": command})))
    };
    assert_eq!(
        answer(r#"printf x > "$TMPDIR/n.txt""#),
        Some(OrchestratorAnswer::ScratchWrite)
    );
    assert_eq!(
        // Unquoted, so written with `/`: bash reads a `\` there as an escape.
        answer(&format!(
            "mkdir -p {}/out",
            scratch.display().to_string().replace('\\', "/")
        )),
        Some(OrchestratorAnswer::ScratchWrite)
    );
    assert_eq!(
        answer(r#"cp package.json "$TMPDIR/p.json""#),
        Some(OrchestratorAnswer::ScratchWrite)
    );
    assert_eq!(answer("npm run lint"), Some(OrchestratorAnswer::LocalRun));
    assert_eq!(
        answer(r#"printf x > "$TMPDIR/n.txt"; npm run lint"#),
        Some(OrchestratorAnswer::LocalRun)
    );
}

/// A temp folder inside the run folder is project files: a write there is a project write.
#[test]
fn a_temp_folder_inside_the_run_folder_is_not_the_temp_folder() {
    let (_t, run, _scratch) = project();
    let inside = run.join("tmp");
    std::fs::create_dir(&inside).unwrap();
    let policy = ReadPolicy {
        scratch_dir: Some(inside.clone()),
        ..Default::default()
    };
    let req = request(
        "Write",
        json!({"file_path": inside.join("a.txt"), "content": "x"}),
    );
    assert_eq!(
        policy.read_only_step_answer(Some(&run), &req),
        Some(OrchestratorAnswer::ProjectWrite)
    );
}

/// The line is classed as if the temp folder (or, with none, an empty folder) were the whole
/// run, so the project's repo lies outside it: `git fetch origin` writes into that repo's
/// `.git`, a write outside the temp folder (`fs.write.outside`), with a temp folder or without.
/// The same held before #926 made a missing run folder fail closed; this pins it. A line that
/// fetches is out of a read-only step's scope by itself, as a network request, so the
/// Orchestrator's answer is none either way.
#[test]
fn a_fetch_counts_as_a_write_outside_the_temp_folder() {
    let (_t, run, scratch) = project();
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "https://example.com/r.git"][..],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&run)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let command = "git fetch origin";
    let line = request("Bash", json!({ "command": command }));
    let no_temp = ReadPolicy {
        sandbox_verified: true,
        ..Default::default()
    };
    let with_temp = ReadPolicy {
        scratch_dir: Some(scratch.clone()),
        ..no_temp.clone()
    };
    let editing = ReadPolicy {
        worktree_edits: true,
        ..no_temp.clone()
    };
    assert!(no_temp.shell_writes_outside_scratch(&run, None, command, &editing, &line));
    assert!(with_temp.shell_writes_outside_scratch(&run, Some(&scratch), command, &editing, &line));
    for policy in [&no_temp, &with_temp] {
        assert_eq!(policy.read_only_step_answer(Some(&run), &line), None);
    }
}
