//! A declarative (`adl.coding`) run whose step edits an existing tracked test is refused
//! (`existing_tests_edited`, sent back as `needs_revision`), but the edit stays in the worktree.
//! The retry changes nothing and says it succeeded: the floors see no change and pass it, and
//! the run completes with the edited test still in place. This test fails on main.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::Harness;
use serde_json::json;
use tamma_workflows::devruns::stages::{DevAgent, DevReply, DevTurn};
use tamma_workflows::devruns::{DevStart, Kind};
use tamma_workflows::ports::{CommandOutcome, CommandRunner, PortError, TurnModels};
use tamma_workflows::shared_flows;

const ORIGINAL_TEST: &str = "test('add', () => { expect(add(1, 2)).toBe(3); });\n";
const WEAKENED_TEST: &str = "test('add', () => {});\n";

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

/// Turn 1 weakens the existing test; every later turn changes nothing and says it succeeded.
#[derive(Debug)]
struct WeakenThenIdle {
    root: std::path::PathBuf,
    turns: AtomicUsize,
}

impl DevAgent for WeakenThenIdle {
    fn turn(&self, _turn: &DevTurn) -> std::result::Result<DevReply, PortError> {
        if self.turns.fetch_add(1, Ordering::SeqCst) == 0 {
            std::fs::write(self.root.join("test/app.test.js"), WEAKENED_TEST).unwrap();
        }
        Ok(DevReply {
            raw: json!({"status": "succeeded", "summary": "done"}).to_string(),
            provider_instance_id: Some("dev-1".into()),
            models: TurnModels::default(),
            ..Default::default()
        })
    }
}

#[test]
fn a_retry_that_changes_nothing_does_not_keep_an_edited_existing_test() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("test")).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    for (k, v) in [("user.email", "t@example.com"), ("user.name", "Test")] {
        git.cmd(&repo).args(["config", k, v]).run().unwrap();
    }
    std::fs::write(repo.join("app.js"), "exports.add = (a, b) => a + b;\n").unwrap();
    std::fs::write(repo.join("test/app.test.js"), ORIGINAL_TEST).unwrap();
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

    let agent = Arc::new(WeakenThenIdle {
        root: repo.clone(),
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
        "stages": [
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
        ]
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

    let test_now = std::fs::read_to_string(repo.join("test/app.test.js")).unwrap();
    assert!(
        !(status == "completed" && test_now != ORIGINAL_TEST),
        "the run completed (after {} turns) with the existing test still edited",
        agent.turns.load(Ordering::SeqCst)
    );
}
