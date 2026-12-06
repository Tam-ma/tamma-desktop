use super::*;
use serde_json::json;

#[test]
fn file_and_search_tools_pass_the_correct_mounted_path_to_review() {
    let policy = ReadPolicy {
        private_tmp_mounted: true,
        ..Default::default()
    };
    let folder = tempfile::tempdir().unwrap();
    let scratch = folder.path().join("scratch");
    for (tool, field) in [
        ("Read", "file_path"),
        ("Edit", "file_path"),
        ("Write", "file_path"),
        ("MultiEdit", "file_path"),
        ("Grep", "path"),
        ("Glob", "path"),
    ] {
        let req = ApprovalRequest {
            request_id: "fixture".into(),
            tool_name: tool.into(),
            input: json!({field:"/tmp/notes","pattern":"find /tmp/notes"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let rewrite = |enabled| {
            policy.rewrite_mounted_tmp_request(
                Some(folder.path()),
                Some(&scratch),
                &[],
                &req,
                enabled,
            )
        };
        let MountedTmpRequest::PassThrough(raw) = rewrite(false) else {
            panic!("expected original {tool} request")
        };
        assert_eq!(raw.input[field], "/tmp/notes");
        let MountedTmpRequest::Translated(mapped) = rewrite(true) else {
            panic!("expected mounted path for {tool}")
        };
        assert_eq!(mapped.input[field], scratch.join("notes").to_str().unwrap());
        assert_eq!(mapped.input["pattern"], "find /tmp/notes");
        let already = policy.rewrite_mounted_tmp_request(
            Some(folder.path()),
            Some(&scratch),
            &[],
            &mapped,
            true,
        );
        assert!(matches!(already, MountedTmpRequest::PassThrough(_)));
    }
}

#[test]
fn reviewing_a_patch_retains_the_metadata_and_order_of_each_change() {
    let folder = tempfile::tempdir().unwrap();
    let scratch = folder.path().join("scratch");
    let policy = ReadPolicy {
        private_tmp_mounted: true,
        ..Default::default()
    };
    let req = ApprovalRequest {
        request_id: "patch".into(),
        tool_name: "apply_patch".into(),
        input: json!({"changes":[{"path":"/tmp/log","kind":"add"},{"path":"notes.md","kind":"update"}]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    let MountedTmpRequest::Translated(mapped) =
        policy.rewrite_mounted_tmp_request(Some(folder.path()), Some(&scratch), &[], &req, true)
    else {
        panic!("expected translated patch")
    };
    assert_eq!(
        mapped.input["changes"],
        json!([{"path":scratch.join("log"),"kind":"add"},{"path":"notes.md","kind":"update"}])
    );
}

#[test]
fn a_mounted_scratch_note_is_in_scope_for_the_runs_file_tools() {
    let temp = tempfile::tempdir().unwrap();
    let run = temp.path().join("project");
    let scratch = temp.path().join("scratch");
    std::fs::create_dir(&run).unwrap();
    std::fs::create_dir(&scratch).unwrap();
    std::fs::write(scratch.join("notes.md"), "review notes").unwrap();
    let policy = ReadPolicy {
        private_tmp_mounted: true,
        sandbox_verified: true,
        worktree_edits: true,
        scratch_dir: Some(scratch),
        ..Default::default()
    };
    for tool in ["Read", "Edit", "Write", "MultiEdit"] {
        let req = ApprovalRequest {
            request_id: "notes".into(),
            tool_name: tool.into(),
            input: json!({"file_path":"/tmp/notes.md"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        assert!(policy.in_scope(Some(&run), &req), "{tool}");
        assert!(
            !ReadPolicy {
                scratch_dir: None,
                ..policy.clone()
            }
            .in_scope(Some(&run), &req),
            "{tool}"
        );
    }
}
