//! Every path that builds a classifier context from a [`ReadPolicy`] reads the environment the
//! launch recorded for the agent's shell, never this process's: each test gives the same request
//! to a policy whose recorded environment holds `T` and to one whose holds nothing, and the
//! answers differ. `T=…; cat "$T"` reads a local `T` only when no inherited `T` may be
//! exported to the program it runs.
use super::*;
use serde_json::json;
use tamma_decide::matrix::InheritedEnv;

/// A checkout, a temp folder beside it (never inside), and a file to read.
fn project() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(temp.path()).unwrap();
    let run = base.join("project");
    let scratch = base.join("scratch");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir(&scratch).unwrap();
    std::fs::write(run.join("README.md"), "hello\n").unwrap();
    (temp, run, scratch)
}

fn bash(command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": command }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

/// The same policy, once with `T` in the recorded environment and once with nothing there.
fn policies(base: ReadPolicy) -> (ReadPolicy, ReadPolicy) {
    let with_t = ReadPolicy {
        inherited_env: Some(InheritedEnv::from_vars([("T", "/etc")])),
        ..base.clone()
    };
    let without = ReadPolicy {
        inherited_env: Some(InheritedEnv::empty_known()),
        ..base
    };
    (with_t, without)
}

fn base(scratch: Option<PathBuf>) -> ReadPolicy {
    ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: scratch,
        ..Default::default()
    }
}

const READ_T: &str = r#"T=README.md; cat "$T""#;

/// `classify_decision`: the operation and the context of the turn's own classification.
#[test]
fn the_turns_classification_reads_the_recorded_environment() {
    let (_t, run, _) = project();
    let (with_t, without) = policies(base(None));
    let req = bash(READ_T);
    let of = |p: &ReadPolicy| format!("{:?}", p.classify_decision("", "", Some(&run), &req));
    assert_ne!(of(&with_t), of(&without));
}

/// `baseline`: the shell decision's context ([`ReadPolicy::shell_context`]).
#[test]
fn the_shell_decision_reads_the_recorded_environment() {
    let (_t, run, _) = project();
    let (with_t, without) = policies(base(None));
    let req = bash(READ_T);
    assert_eq!(without.baseline(Some(&run), &req), Baseline::Run);
    assert_ne!(with_t.baseline(Some(&run), &req), Baseline::Run);
}

/// `net_parts`, with a checkout (through [`ReadPolicy::shell_context`]) and without one: the
/// host a local `T` names is read; an inherited one is not.
#[test]
fn the_network_scan_reads_the_recorded_environment() {
    let (_t, run, _) = project();
    let (with_t, without) = policies(base(None));
    let req = bash(r#"T=example.com; curl "https://$T/""#);
    let hosts = |p: &ReadPolicy, root: Option<&Path>| {
        p.net_parts(root, &req)
            .iter()
            .map(|part| format!("{:?}", part.targets))
            .collect::<Vec<_>>()
    };
    for root in [Some(run.as_path()), None] {
        assert_ne!(hosts(&with_t, root), hosts(&without, root), "{root:?}");
    }
}

/// `writes_outside_scratch`: the shell parts and the context it classes against the temp
/// folder. A write a local `T` places in the temp folder stays there.
#[test]
fn the_temp_folder_check_reads_the_recorded_environment() {
    let (_t, run, scratch) = project();
    let (with_t, without) = policies(base(Some(scratch.clone())));
    let req = bash(&format!(
        r#"T={}/out.txt; touch "$T""#,
        scratch.display().to_string().replace('\\', "/")
    ));
    assert!(!without.writes_outside_scratch(Some(&run), &req));
    assert!(with_t.writes_outside_scratch(Some(&run), &req));
}

/// `read_only_step_answer`: [`ReadPolicy::shell_writes_outside_scratch`]'s context.
#[test]
fn the_read_only_step_reads_the_recorded_environment() {
    let (_t, run, scratch) = project();
    let read_only = ReadPolicy {
        worktree_edits: false,
        ..base(Some(scratch.clone()))
    };
    let (with_t, without) = policies(read_only);
    let req = bash(&format!(
        r#"T={}/out.txt; touch "$T""#,
        scratch.display().to_string().replace('\\', "/")
    ));
    assert_eq!(
        without.read_only_step_answer(Some(&run), &req),
        Some(OrchestratorAnswer::ScratchWrite)
    );
    assert_ne!(
        with_t.read_only_step_answer(Some(&run), &req),
        Some(OrchestratorAnswer::ScratchWrite)
    );
}

/// With no recorded environment the policy reads this process's (read once, [`ProcessEnvMemo`]),
/// so a `T` this process has is inherited.
#[test]
fn a_policy_with_no_recorded_environment_reads_this_process() {
    let (_t, run, _) = project();
    let req = bash(READ_T);
    let classified = |vars: &[(&str, &str)]| {
        let _env = tamma_decide::matrix::host_disk::hermetic_env(vars);
        let unrecorded = ReadPolicy {
            inherited_env: None,
            ..base(None)
        };
        format!(
            "{:?}",
            unrecorded.classify_decision("", "", Some(&run), &req)
        )
    };
    assert_ne!(classified(&[]), classified(&[("T", "/etc")]));
}
