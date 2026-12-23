//! #1153: on the declarative (`adl.coding` flow) path, an edit to an existing tracked test
//! that Tamma refused (`existing_tests_edited`) stayed in the worktree. A retry that changed
//! nothing passed the floors (they ran only on a changed worktree) and the run completed with
//! the edited test: a false "done". These tests hold the flow path to the native one: every
//! editing turn and `verify_gate` compare the tracked tests with the base, a refused edit is
//! put back, and nothing the person had before the run counts as an edit.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::devruns::stages::{DevAgent, DevReply, DevTurn};
use tamma_workflows::devruns::{DevStart, Kind};
use tamma_workflows::ports::{CommandOutcome, CommandRunner, PortError, TurnModels};
use tamma_workflows::shared_flows;

const ORIGINAL_TEST: &str = "test('add', () => {\n  expect(add(1, 2)).toBe(3);\n});\n";
const WEAKENED_TEST: &str = "test('add', () => {});\n";
/// The same test, re-indented by a formatter.
const REINDENTED_TEST: &str = "test('add', () => {\n    expect(add(1, 2)).toBe(3);\n});\n";
/// The same test with Windows line ends only.
const CRLF_TEST: &str = "test('add', () => {\r\n  expect(add(1, 2)).toBe(3);\r\n});\r\n";
const TEST_FILE: &str = "test/app.test.js";

#[derive(Debug)]
struct Passing;

impl CommandRunner for Passing {
    fn run(&self, _cwd: &Path, _argv: &[String], _timeout: std::time::Duration) -> CommandOutcome {
        CommandOutcome {
            exit_code: Some(0),
            output_tail: "1 passed\n".into(),
            full_output: None,
            report: None,
            timed_out: false,
        }
    }
}

/// Writes `first` over the test on its first turn (when given); every later turn changes
/// nothing and says it succeeded.
#[derive(Debug)]
struct EditThenIdle {
    root: PathBuf,
    first: Option<&'static str>,
    turns: AtomicUsize,
}

impl DevAgent for EditThenIdle {
    fn turn(&self, _turn: &DevTurn) -> std::result::Result<DevReply, PortError> {
        if self.turns.fetch_add(1, Ordering::SeqCst) == 0 {
            if let Some(text) = self.first {
                std::fs::write(self.root.join(TEST_FILE), text).unwrap();
            }
        }
        Ok(DevReply {
            raw: json!({"status": "succeeded", "summary": "done"}).to_string(),
            provider_instance_id: Some("dev-1".into()),
            models: TurnModels::default(),
            ..Default::default()
        })
    }
}

/// build → verify → complete, as the recorded run had it.
fn build_then_verify() -> Value {
    json!([
        {
            "kind": "model",
            "stage_id": "build",
            "role": "developer",
            "brief": "Implement the change.",
            "tools": "edit",
            "on": { "succeeded": "verify", "needs_revision": "build", "failed": "escalate" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test"] },
            "on": { "passed": "complete", "failed": "build" }
        }
    ])
}

struct Ran {
    status: String,
    turns: usize,
    test_now: String,
}

/// A repo whose `test/app.test.js` holds [`ORIGINAL_TEST`] at its commit, `before_run` written
/// over it (uncommitted) before the run starts, and a run of the flow `stages` whose agent
/// writes `first` on its first turn.
fn run(stages: Value, before_run: Option<&str>, first: Option<&'static str>) -> Ran {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("test")).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    for (k, v) in [
        ("user.email", "t@example.com"),
        ("user.name", "Test"),
        ("core.autocrlf", "false"),
    ] {
        git.cmd(&repo).args(["config", k, v]).run().unwrap();
    }
    std::fs::write(repo.join("app.js"), "exports.add = (a, b) => a + b;\n").unwrap();
    std::fs::write(repo.join(TEST_FILE), ORIGINAL_TEST).unwrap();
    git.cmd(&repo).args(["add", "."]).run().unwrap();
    git.cmd(&repo).args(["commit", "-m", "init"]).run().unwrap();
    let base_oid = String::from_utf8_lossy(
        &git.cmd(&repo)
            .args(["rev-parse", "HEAD"])
            .run()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_owned();
    if let Some(text) = before_run {
        std::fs::write(repo.join(TEST_FILE), text).unwrap();
    }

    let agent = Arc::new(EditThenIdle {
        root: repo.clone(),
        first,
        turns: AtomicUsize::new(0),
    });
    let h = Harness::new();
    let mut cfg = h.config();
    cfg.devruns.enabled = true;
    cfg.ports.dev_agent = Some(agent.clone());
    cfg.ports.runner = Arc::new(Passing);
    cfg.ports.workspace = Some(Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    ));
    let wf = common::open_after_tutorial(cfg, Arc::new(|_| Ok(()))).unwrap();
    wf.confirm_caller_test_commands_for_tests();
    let doc = json!({
        "id": "adl.coding",
        "version": "2.0.0",
        "requires": { "engine": ">=3" },
        "title": "Sample coding flow",
        "description": "Synthetic engine-3 coding flow for tests.",
        "bounds": { "max_steps": 12, "max_rounds": 4, "max_review_rounds": 2 },
        "triggers": { "coding-task": { "each_start_runs": true } },
        "stages": stages,
    });
    let loaded = shared_flows::load(&[("adl.coding", &doc.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    wf.set_shared_flows(loaded);

    let run_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj-1".into(),
            thread_id: Some("thr-1".into()),
            work_workflow_id: String::new(),
            work_stage: "impl".into(),
            request: "Add sub helper".into(),
            labels: Vec::new(),
            worktree: repo.clone(),
            origin: "chat".into(),
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid: Some(base_oid),
            parent_run_id: None,
            request_id: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let status = wf.devrun_drive(&run_id).unwrap();
    Ran {
        status,
        turns: agent.turns.load(Ordering::SeqCst),
        test_now: std::fs::read_to_string(repo.join(TEST_FILE)).unwrap(),
    }
}

/// (a) The recorded layout: turn 1 weakens the existing test and is refused; turn 2 changes
/// nothing. The run never completes with the weakened test: the refused edit is put back, and
/// the retry's own check against the base sees the test as it was.
#[test]
fn a_retry_that_changes_nothing_does_not_keep_an_edited_existing_test() {
    let ran = run(build_then_verify(), None, Some(WEAKENED_TEST));
    assert!(
        !(ran.status == "completed" && ran.test_now != ORIGINAL_TEST),
        "the run completed (after {} turns) with the existing test still edited",
        ran.turns
    );
    assert_eq!(ran.test_now, ORIGINAL_TEST, "the refused edit is put back");
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 2, "one refusal, one retry");
}

/// (a) `verify_gate` compares with the base too: an edit the editing floors did not refuse
/// (here a read-only review that wrote the test anyway) never passes verify.
#[test]
fn verify_never_passes_with_an_existing_test_edited() {
    let stages = json!([
        {
            "kind": "model",
            "stage_id": "review",
            "role": "reviewer",
            "brief": "Review the change.",
            "tools": "read_only",
            "on": { "succeeded": "verify", "failed": "verify" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test"] },
            "on": { "passed": "complete", "failed": "escalate" }
        }
    ]);
    let ran = run(stages, None, Some(WEAKENED_TEST));
    assert!(
        !(ran.status == "completed" && ran.test_now != ORIGINAL_TEST),
        "verify passed with the existing test still edited"
    );
}

/// (b) What the person had before the run is the base it is held to: their own uncommitted
/// change to the test is no edit, so the checks on every turn and at verify let it stand.
#[test]
fn the_persons_own_change_made_before_the_run_stands() {
    let ran = run(build_then_verify(), Some(WEAKENED_TEST), None);
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 1, "never refused");
    assert_eq!(ran.test_now, WEAKENED_TEST, "the person's change is kept");
}

/// (c) A tool that only re-indented the test changed it, so it is refused once and put back;
/// the next turn goes on. It never loops on the same refusal.
#[test]
fn a_reformatted_test_is_put_back_once_and_the_run_goes_on() {
    let ran = run(build_then_verify(), None, Some(REINDENTED_TEST));
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 2, "refused once, then the run went on");
    assert_eq!(ran.test_now, ORIGINAL_TEST);
}

/// (c) Line ends alone are not an edit: nothing is refused or asked again.
#[test]
fn line_ends_alone_are_no_edit() {
    let ran = run(build_then_verify(), None, Some(CRLF_TEST));
    assert_eq!(ran.status, "completed");
    assert_eq!(ran.turns, 1, "never refused");
    assert_eq!(ran.test_now, CRLF_TEST);
}
