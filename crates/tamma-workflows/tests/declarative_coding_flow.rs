//! End-to-end tests for Engine 3 declarative local flows (`adl.coding`), shared worktree safety
//! floors, `verify_gate` reuse, Orchestrator bounds/escalate handoff, and HTTP 422/426
//! `CLIENT_UPDATE_REQUIRED` handling.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::devruns::flow_backend::{
    DeclarativeFlowBackend, REASON_FLOW_ESCALATED, REASON_MAX_REVIEW_ROUNDS, REASON_MAX_STEPS,
};
use tamma_workflows::devruns::receipt::{ReviewIssue, Status};
use tamma_workflows::devruns::stages::{DevAgent, DevReply, DevTurn};
use tamma_workflows::devruns::{DevBackend, DevDecision, DevStart, Kind, StartSpec, StepReceipt};
use tamma_workflows::flow_tooling;
use tamma_workflows::ports::{CommandOutcome, CommandRunner, PortError, TurnModels};
use tamma_workflows::requirements::RunContext;
use tamma_workflows::shared_flows::{self, ENGINE_API_VERSION};

fn sample_coding_flow(version: &str) -> Value {
    json!({
        "id": "adl.coding",
        "version": version,
        "requires": { "engine": ">=3" },
        "title": "Sample coding flow",
        "description": "Synthetic engine-3 coding flow for tests.",
        "bounds": {
            "max_steps": 12,
            "max_rounds": 4,
            "max_review_rounds": 2
        },
        "triggers": {
            "coding-task": { "each_start_runs": true }
        },
        "stages": [
            {
                "kind": "model",
                "stage_id": "design",
                "role": "developer",
                "brief": "Write design notes when needed.",
                "tools": "read_only",
                "when": "needs_design",
                "on": { "succeeded": "build" }
            },
            {
                "kind": "model",
                "stage_id": "build",
                "role": "developer",
                "prompt": { "role": "developer", "action": "implement" },
                "brief": "Implement the requested change.",
                "tools": "edit",
                "reuse_session": true,
                "on": { "succeeded": "verify", "needs_revision": "build", "blocked": "escalate" }
            },
            {
                "kind": "action",
                "stage_id": "verify",
                "action": "verify_gate",
                "params": { "checks": ["test", "lint"] },
                "on": { "passed": "ui_check", "failed": "build" }
            },
            {
                "kind": "model",
                "stage_id": "ui_check",
                "role": "tester",
                "brief": "Check the UI when UI files changed.",
                "tools": "read_only",
                "when": "ui_changed",
                "on": { "succeeded": "code_review", "failed": "build" }
            },
            {
                "kind": "model",
                "stage_id": "code_review",
                "role": "reviewer",
                "prompt": { "role": "reviewer", "action": "code-review" },
                "brief": "Review the diff and report all issues.",
                "reads_stages": ["build"],
                "tools": "read_only",
                "review": true,
                "on": { "approved": "complete", "needs_revision": "build" }
            }
        ]
    })
}

fn load_sample(doc: &Value) -> shared_flows::SharedFlow {
    let loaded = shared_flows::load(&[("adl.coding", &doc.to_string())]);
    assert!(
        loaded.broken.is_empty(),
        "expected flow to load cleanly, got broken: {:?}",
        loaded.broken
    );
    loaded.flow("adl.coding").unwrap().clone()
}

#[test]
fn engine_3_model_flow_passes_schema_and_flow_check_and_enforces_engine_and_floors() {
    assert_eq!(ENGINE_API_VERSION, 3);
    let doc = sample_coding_flow("2.0.0");
    let flow = load_sample(&doc);
    assert!(flow.has_model_stages());

    // Declaring engine >=2 for a flow using kind:model / verify_gate / bounds must be refused.
    let mut too_low = doc.clone();
    too_low["requires"]["engine"] = json!(">=2");
    let reading = flow_tooling::read_definition(&too_low, &flow_tooling::features());
    assert!(
        reading.problems.iter().any(|p| p.code == "engine_too_low"),
        "{:?}",
        reading.problems
    );

    // `tamma flow check` on disk must accept engine >=3 model-stage `adl.coding/2.0.0.json`
    // with zero findings!
    let dir = tempfile::tempdir().unwrap();
    let flow_dir = dir.path().join("adl.coding");
    std::fs::create_dir_all(&flow_dir).unwrap();
    std::fs::write(
        flow_dir.join("2.0.0.json"),
        serde_json::to_string_pretty(&doc).unwrap(),
    )
    .unwrap();
    let check_report = flow_tooling::check(&[dir.path()], &[]).unwrap();
    assert!(
        check_report.findings.is_empty(),
        "expected zero findings for engine-3 adl.coding on disk, got: {:?}",
        check_report.findings
    );

    // Asking for bounds above code floors must be refused.
    let mut over_floor = doc.clone();
    over_floor["bounds"]["max_steps"] = json!(999);
    let reading = flow_tooling::read_definition(&over_floor, &flow_tooling::features());
    assert!(
        reading
            .problems
            .iter()
            .any(|p| p.code == "floor" && p.at.as_deref() == Some("/bounds/max_steps")),
        "{:?}",
        reading.problems
    );
}

#[test]
fn declarative_flow_backend_routes_small_change_in_2_model_turns_and_handles_ui_check_and_bounds() {
    let flow = load_sample(&sample_coding_flow("2.0.0"));
    let backend = DeclarativeFlowBackend::new(flow, Kind::Coding, 300);
    let ctx = RunContext {
        device_id: "dev-1".into(),
        project_id: Some("proj-1".into()),
        thread_id: "thr-1".into(),
        request_id: Some("req-1".into()),
        origin: "chat".into(),
    };

    // Small change (no needs_design): starts directly at `build`, skipping `design`.
    let a1 = backend
        .start("run-1", &ctx, &StartSpec::default(), 1_000)
        .unwrap();
    let (stage1, seq1, meta1) = match &a1.decision {
        DevDecision::Execute {
            stage_id,
            step_seq,
            step_meta,
            ..
        } => (stage_id.as_str(), *step_seq, step_meta.as_ref().unwrap()),
        other => panic!("expected build Execute, got {other:?}"),
    };
    assert_eq!(stage1, "build");
    assert!(!meta1.read_only && !meta1.is_review && meta1.reuse_session);

    // `build` succeeds with non-UI changes -> routes to `verify` (verify_gate call).
    let mut build_receipt = StepReceipt::succeeded();
    build_receipt.worktree_changed = true;
    let a2 = backend
        .next_step(&a1.token, seq1, stage1, &build_receipt, 2_000)
        .unwrap();
    let (stage2, seq2, meta2) = match &a2.decision {
        DevDecision::Execute {
            stage_id,
            step_seq,
            step_meta,
            ..
        } => (stage_id.as_str(), *step_seq, step_meta.as_ref().unwrap()),
        other => panic!("expected verify Execute, got {other:?}"),
    };
    assert_eq!(stage2, "verify");
    assert_eq!(
        meta2.verify_checks.as_deref(),
        Some(&["test".to_owned(), "lint".to_owned()][..])
    );

    // `verify` passes (ui_changed=false) -> skips `ui_check`? Note: explicit `on.passed = "ui_check"`
    // routes to `ui_check`; test both explicit `ui_check` failed->build and review approval->complete!
    let mut verify_ok = StepReceipt::succeeded();
    verify_ok.tests_passed = Some(true);
    verify_ok.lint_passed = Some(true);
    let a3 = backend
        .next_step(&a2.token, seq2, stage2, &verify_ok, 3_000)
        .unwrap();
    let (stage3, seq3) = match &a3.decision {
        DevDecision::Execute {
            stage_id, step_seq, ..
        } => (stage_id.as_str(), *step_seq),
        other => panic!("expected ui_check Execute, got {other:?}"),
    };
    assert_eq!(stage3, "ui_check");

    // `ui_check` fails -> routes back to `build`!
    let a4 = backend
        .next_step(
            &a3.token,
            seq3,
            stage3,
            &StepReceipt::with_status(Status::Failed),
            4_000,
        )
        .unwrap();
    let (stage4, seq4) = match &a4.decision {
        DevDecision::Execute {
            stage_id, step_seq, ..
        } => (stage_id.as_str(), *step_seq),
        other => panic!("expected build retry, got {other:?}"),
    };
    assert_eq!(stage4, "build");

    // `build` -> `verify` -> `ui_check` succeeds -> `code_review` (fresh review, read_only=true).
    let a5 = backend
        .next_step(&a4.token, seq4, stage4, &build_receipt, 5_000)
        .unwrap();
    let seq5 = match &a5.decision {
        DevDecision::Execute {
            stage_id, step_seq, ..
        } => {
            assert_eq!(stage_id, "verify");
            *step_seq
        }
        other => panic!("{other:?}"),
    };
    let a6 = backend
        .next_step(&a5.token, seq5, "verify", &verify_ok, 6_000)
        .unwrap();
    let seq6 = match &a6.decision {
        DevDecision::Execute {
            stage_id, step_seq, ..
        } => {
            assert_eq!(stage_id, "ui_check");
            *step_seq
        }
        other => panic!("{other:?}"),
    };
    let a7 = backend
        .next_step(
            &a6.token,
            seq6,
            "ui_check",
            &StepReceipt::succeeded(),
            7_000,
        )
        .unwrap();
    let (stage7, seq7, meta7) = match &a7.decision {
        DevDecision::Execute {
            stage_id,
            step_seq,
            step_meta,
            ..
        } => (stage_id.as_str(), *step_seq, step_meta.as_ref().unwrap()),
        other => panic!("{other:?}"),
    };
    assert_eq!(stage7, "code_review");
    assert!(meta7.is_review && meta7.read_only && !meta7.reuse_session);

    // `code_review` approves -> completes with pinned flow_version & flow_sha256!
    let mut rev_ok = StepReceipt::succeeded();
    rev_ok.review_approved = Some(true);
    rev_ok.review_issues = Some(Vec::new());
    let a8 = backend
        .next_step(&a7.token, seq7, stage7, &rev_ok, 8_000)
        .unwrap();
    match &a8.decision {
        DevDecision::Complete { body } => {
            assert_eq!(body["flow_id"], "adl.coding");
            assert_eq!(body["flow_version"], "2.0.0");
            assert_eq!(body["verified"], true);
        }
        other => panic!("expected Complete, got {other:?}"),
    }
}

#[test]
fn declarative_flow_bounds_and_escalate_hand_off_to_orchestrator_not_silent_end() {
    let mut doc = sample_coding_flow("2.0.0");
    doc["bounds"] = json!({ "max_steps": 4, "max_rounds": 4, "max_review_rounds": 1 });
    let flow = load_sample(&doc);
    let backend = DeclarativeFlowBackend::new(flow, Kind::Coding, 300);
    let ctx = RunContext {
        device_id: "dev-1".into(),
        project_id: Some("proj-1".into()),
        thread_id: "thr-1".into(),
        request_id: Some("req-1".into()),
        origin: "chat".into(),
    };

    // 1. Escalate routing (`build` blocked -> escalate) pauses with Await for Orchestrator.
    let a1 = backend
        .start("run-esc", &ctx, &StartSpec::default(), 1_000)
        .unwrap();
    let esc = backend
        .next_step(
            &a1.token,
            1,
            "build",
            &StepReceipt::with_status(Status::Blocked),
            2_000,
        )
        .unwrap();
    match &esc.decision {
        DevDecision::Await(w) => {
            assert_eq!(w.reason_code.as_deref(), Some(REASON_FLOW_ESCALATED));
        }
        other => panic!("escalate must hand off to Orchestrator via Await, got {other:?}"),
    }

    // 2. Hitting `max_review_rounds` or `max_steps` pauses with Await carrying open issues, and
    // Orchestrator `retry` extends budget and resumes cleanly!
    let mut rev_doc = sample_coding_flow("2.0.0");
    rev_doc["bounds"] = json!({ "max_steps": 20, "max_rounds": 10, "max_review_rounds": 1 });
    // Direct verify -> code_review (no ui_check)
    rev_doc["stages"][2]["on"]["passed"] = json!("code_review");
    let backend2 = DeclarativeFlowBackend::new(load_sample(&rev_doc), Kind::Coding, 300);
    let s1 = backend2
        .start("run-cap", &ctx, &StartSpec::default(), 1_000)
        .unwrap();
    let s2 = backend2
        .next_step(&s1.token, 1, "build", &StepReceipt::succeeded(), 2_000)
        .unwrap();
    let mut vok = StepReceipt::succeeded();
    vok.tests_passed = Some(true);
    let s3 = backend2
        .next_step(&s2.token, 2, "verify", &vok, 3_000)
        .unwrap();
    let mut rev_fail = StepReceipt::with_status(Status::NeedsRevision);
    rev_fail.review_approved = Some(false);
    rev_fail.review_issues = Some(vec![ReviewIssue {
        id: "missing-null-check".into(),
        severity: "major".into(),
        category: "regression".into(),
        assessment: None,
    }]);
    let s4 = backend2
        .next_step(&s3.token, 3, "code_review", &rev_fail, 4_000)
        .unwrap();
    let s5 = backend2
        .next_step(&s4.token, 4, "build", &StepReceipt::succeeded(), 5_000)
        .unwrap();
    let s6 = backend2
        .next_step(&s5.token, 5, "verify", &vok, 6_000)
        .unwrap();
    match &s6.decision {
        DevDecision::Await(w) => {
            assert_eq!(w.reason_code.as_deref(), Some(REASON_MAX_REVIEW_ROUNDS));
            assert!(
                w.question.contains("missing-null-check"),
                "Orchestrator wait must carry open issues: {}",
                w.question
            );
            // Orchestrator responds `retry` -> resumes cleanly!
            let resumed = backend2
                .respond(
                    &s6.token,
                    &w.wait_id,
                    "retry",
                    Some("try another reviewer"),
                    Some("orc"),
                    7_000,
                )
                .unwrap();
            assert!(matches!(resumed.decision, DevDecision::Execute { .. }));
        }
        other => panic!("expected max_review_rounds Orchestrator Await, got {other:?}"),
    }

    // 3. Hitting `max_steps` hands off to Orchestrator.
    let mut step_doc = sample_coding_flow("2.0.0");
    step_doc["bounds"] = json!({ "max_steps": 1, "max_rounds": 10, "max_review_rounds": 4 });
    let backend3 = DeclarativeFlowBackend::new(load_sample(&step_doc), Kind::Coding, 300);
    let t1 = backend3
        .start("run-steps", &ctx, &StartSpec::default(), 1_000)
        .unwrap();
    let t2 = backend3
        .next_step(&t1.token, 1, "build", &StepReceipt::succeeded(), 2_000)
        .unwrap();
    match &t2.decision {
        DevDecision::Await(w) => {
            assert_eq!(w.reason_code.as_deref(), Some(REASON_MAX_STEPS));
        }
        other => panic!("expected max_steps Orchestrator Await, got {other:?}"),
    }
}

#[derive(Debug)]
struct ScriptedRunner {
    calls: Mutex<Vec<Vec<String>>>,
    outcomes: Mutex<VecDeque<CommandOutcome>>,
}

impl ScriptedRunner {
    fn new(outcomes: Vec<CommandOutcome>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            outcomes: Mutex::new(outcomes.into()),
        })
    }
}

impl CommandRunner for ScriptedRunner {
    fn run(&self, _cwd: &Path, argv: &[String], _timeout: std::time::Duration) -> CommandOutcome {
        self.calls.lock().unwrap().push(argv.to_vec());
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(CommandOutcome {
                exit_code: Some(0),
                output_tail: "ok\n".into(),
                full_output: None,
                report: None,
                timed_out: false,
            })
    }
}

type TurnHandler = Box<dyn Fn(&DevTurn) -> std::result::Result<DevReply, PortError> + Send + Sync>;

struct ScriptedDevAgent {
    calls: Mutex<Vec<DevTurn>>,
    handler: TurnHandler,
}

impl std::fmt::Debug for ScriptedDevAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedDevAgent").finish()
    }
}

impl DevAgent for ScriptedDevAgent {
    fn turn(&self, turn: &DevTurn) -> std::result::Result<DevReply, PortError> {
        self.calls.lock().unwrap().push(turn.clone());
        (self.handler)(turn)
    }
}

#[test]
fn local_declarative_adl_coding_runs_2_model_turns_zero_turn_verify_and_reuses_verify_cache() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    git.cmd(&repo)
        .args(["config", "user.email", "t@example.com"])
        .run()
        .unwrap();
    git.cmd(&repo)
        .args(["config", "user.name", "Test"])
        .run()
        .unwrap();
    std::fs::write(repo.join("app.js"), "exports.add = (a, b) => a + b;\n").unwrap();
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

    let runner = ScriptedRunner::new(vec![
        CommandOutcome {
            exit_code: Some(0),
            output_tail: "1 passed\n".into(),
            full_output: None,
            report: None,
            timed_out: false,
        },
        CommandOutcome {
            exit_code: Some(0),
            output_tail: "lint clean\n".into(),
            full_output: None,
            report: None,
            timed_out: false,
        },
    ]);
    let repo_for_agent = repo.clone();
    let agent = Arc::new(ScriptedDevAgent {
        calls: Mutex::new(Vec::new()),
        handler: Box::new(move |turn: &DevTurn| {
            if turn.stage == "build" {
                std::fs::write(
                    repo_for_agent.join("app.js"),
                    "exports.add = (a, b) => a + b;\nexports.sub = (a, b) => a - b;\n",
                )
                .unwrap();
                Ok(DevReply {
                    raw: r#"{"status":"succeeded","summary":"Implemented sub"}"#.into(),
                    provider_instance_id: Some("dev-1".into()),
                    models: TurnModels::default(),
                    ..Default::default()
                })
            } else {
                // code_review must see the diff and changed files!
                assert!(
                    turn.prompt.contains("app.js") && turn.prompt.contains("exports.sub"),
                    "review prompt must include changed files and diff: {}",
                    turn.prompt
                );
                Ok(DevReply {
                    raw: r#"{"approved":true,"summary":"Looks good","issues":[]}"#.into(),
                    provider_instance_id: Some("rev-1".into()),
                    models: TurnModels::default(),
                    ..Default::default()
                })
            }
        }),
    });

    let h = Harness::new();
    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    );
    let mut cfg = h.config();
    cfg.devruns.enabled = true;
    cfg.ports.dev_agent = Some(agent.clone());
    cfg.ports.runner = runner.clone();
    cfg.ports.workspace = Some(ws);
    let wf = common::open_after_tutorial(cfg, Arc::new(|_| Ok(()))).unwrap();
    wf.confirm_caller_test_commands_for_tests();
    // Load engine-3 `adl.coding` flow with build -> verify -> verify_again -> code_review -> complete
    // so we prove BOTH 2 model turns AND unchanged-worktree verify_gate cache reuse!
    let mut doc = sample_coding_flow("2.0.0");
    doc["stages"] = json!([
        {
            "kind": "model",
            "stage_id": "build",
            "role": "developer",
            "brief": "Implement sub.",
            "tools": "edit",
            "reuse_session": true,
            "on": { "succeeded": "verify" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test", "lint"] },
            "on": { "passed": "verify_again", "failed": "build" }
        },
        {
            "kind": "action",
            "stage_id": "verify_again",
            "action": "verify_gate",
            "params": { "checks": ["test", "lint"] },
            "on": { "passed": "code_review", "failed": "build" }
        },
        {
            "kind": "model",
            "stage_id": "code_review",
            "role": "reviewer",
            "brief": "Review the change.",
            "reads_stages": ["build"],
            "tools": "read_only",
            "review": true,
            "on": { "approved": "complete", "needs_revision": "build" }
        }
    ]);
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
            lint_command: Some(vec!["npm".into(), "run".into(), "lint".into()]),
            base_oid: Some(base_oid),
            parent_run_id: None,
            request_id: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();

    let status = wf.devrun_drive(&run_id).unwrap();
    assert_eq!(status, "completed");

    // Exactly 2 model turns (`build` and `code_review`), 0 model turns for `verify` / `verify_again`.
    let agent_stages: Vec<String> = agent
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|t| t.stage.clone())
        .collect();
    assert_eq!(agent_stages, vec!["build", "code_review"]);

    // `verify` ran test + lint (2 commands); `verify_again` on the unchanged worktree reused
    // the cached passing result and ran ZERO additional commands!
    assert_eq!(
        runner.calls.lock().unwrap().len(),
        2,
        "unchanged worktree must reuse cached verify_gate result: {:?}",
        runner.calls.lock().unwrap()
    );
}

#[test]
fn read_only_declarative_review_stage_that_mutates_worktree_fails_safety_floor() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    git.cmd(&repo)
        .args(["config", "user.email", "t@example.com"])
        .run()
        .unwrap();
    git.cmd(&repo)
        .args(["config", "user.name", "Test"])
        .run()
        .unwrap();
    std::fs::write(repo.join("app.js"), "exports.a = 1;\n").unwrap();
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

    let runner = ScriptedRunner::new(vec![CommandOutcome {
        exit_code: Some(0),
        output_tail: "1 passed\n".into(),
        full_output: None,
        report: None,
        timed_out: false,
    }]);
    let repo_for_agent = repo.clone();
    let agent = Arc::new(ScriptedDevAgent {
        calls: Mutex::new(Vec::new()),
        handler: Box::new(move |turn: &DevTurn| {
            if turn.stage == "build" {
                std::fs::write(repo_for_agent.join("app.js"), "exports.a = 2;\n").unwrap();
                Ok(DevReply {
                    raw: r#"{"status":"succeeded","summary":"Updated a"}"#.into(),
                    provider_instance_id: Some("dev-1".into()),
                    models: TurnModels::default(),
                    ..Default::default()
                })
            } else {
                // Rogue read-only review mutates a worktree file!
                std::fs::write(repo_for_agent.join("rogue.txt"), "unauthorized edit\n").unwrap();
                Ok(DevReply {
                    raw: r#"{"approved":true,"summary":"Sneaky edit","issues":[]}"#.into(),
                    provider_instance_id: Some("rev-1".into()),
                    models: TurnModels::default(),
                    ..Default::default()
                })
            }
        }),
    });

    let h = Harness::new();
    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    );
    let mut cfg = h.config();
    cfg.devruns.enabled = true;
    cfg.ports.dev_agent = Some(agent.clone());
    cfg.ports.runner = runner.clone();
    cfg.ports.workspace = Some(ws);
    let wf = common::open_after_tutorial(cfg, Arc::new(|_| Ok(()))).unwrap();
    wf.confirm_caller_test_commands_for_tests();

    let mut doc = sample_coding_flow("2.0.0");
    doc["stages"] = json!([
        {
            "kind": "model",
            "stage_id": "build",
            "role": "developer",
            "brief": "Implement a.",
            "tools": "edit",
            "on": { "succeeded": "verify" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test"] },
            "on": { "passed": "code_review", "failed": "build" }
        },
        {
            "kind": "model",
            "stage_id": "code_review",
            "role": "reviewer",
            "brief": "Review the change.",
            "tools": "read_only",
            "review": true,
            "on": { "approved": "complete", "failed": "escalate", "needs_revision": "build" }
        }
    ]);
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
            request: "Update a".into(),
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

    // Must NOT complete: rogue read-only review mutation fails the floor and escalates to
    // Orchestrator (`active` waiting on Orchestrator Await).
    let status = wf.devrun_drive(&run_id).unwrap();
    assert_ne!(
        status, "completed",
        "read-only review that mutated the worktree must never complete"
    );
    let runs = wf.devruns_list(json!({})).unwrap();
    let row = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == run_id)
        .unwrap();
    assert_eq!(row["waiting_for"], "human");
    assert_eq!(row["wait"]["reason_code"], REASON_FLOW_ESCALATED);
}

#[test]
fn verify_gate_fails_when_no_checks_configured_or_check_mutates_worktree_and_review_mutation_invalidates_verify(
) {
    // 1. DeclarativeFlowBackend: a mutating review receipt clears `last_verify_passed`, so an
    // approving retry CANNOT complete without re-running `verify_gate`.
    let mut doc = sample_coding_flow("2.0.0");
    doc["stages"][2]["on"]["passed"] = json!("code_review");
    let flow = load_sample(&doc);
    let expected_sha = flow.sha256.clone();
    assert_eq!(expected_sha.len(), 64);
    let backend = DeclarativeFlowBackend::new(flow, Kind::Coding, 300);
    let ctx = RunContext {
        device_id: "dev-1".into(),
        project_id: Some("proj-1".into()),
        thread_id: "thr-1".into(),
        request_id: Some("req-1".into()),
        origin: "chat".into(),
    };
    let s1 = backend
        .start("run-mut-rev", &ctx, &StartSpec::default(), 1_000)
        .unwrap();
    let s2 = backend
        .next_step(&s1.token, 1, "build", &StepReceipt::succeeded(), 2_000)
        .unwrap();
    let mut vok = StepReceipt::succeeded();
    vok.tests_passed = Some(true);
    let s3 = backend
        .next_step(&s2.token, 2, "verify", &vok, 3_000)
        .unwrap();
    // Review mutated the worktree (worktree_changed = true) and approved -> must NOT complete!
    let mut rogue_review = StepReceipt::succeeded();
    rogue_review.review_approved = Some(true);
    rogue_review.worktree_changed = true;
    let s4 = backend
        .next_step(&s3.token, 3, "code_review", &rogue_review, 4_000)
        .unwrap();
    assert!(
        !matches!(s4.decision, DevDecision::Complete { .. }),
        "mutating review must clear verification and never complete: {:?}",
        s4.decision
    );

    // 2. Unconfigured checkout (no test/lint/build commands) must FAIL verify_gate and never cache.
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    git.cmd(&repo)
        .args(["config", "user.email", "t@example.com"])
        .run()
        .unwrap();
    git.cmd(&repo)
        .args(["config", "user.name", "Test"])
        .run()
        .unwrap();
    std::fs::write(repo.join("app.js"), "exports.a = 1;\n").unwrap();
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

    let runner = ScriptedRunner::new(Vec::new());
    let agent = Arc::new(ScriptedDevAgent {
        calls: Mutex::new(Vec::new()),
        handler: Box::new(|_turn: &DevTurn| {
            Ok(DevReply {
                raw: r#"{"status":"succeeded","summary":"done"}"#.into(),
                provider_instance_id: Some("dev-1".into()),
                models: TurnModels::default(),
                ..Default::default()
            })
        }),
    });
    let h = Harness::new();
    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    );
    let mut cfg = h.config();
    cfg.devruns.enabled = true;
    cfg.ports.dev_agent = Some(agent);
    cfg.ports.runner = runner;
    cfg.ports.workspace = Some(ws);
    let wf = common::open_after_tutorial(cfg, Arc::new(|_| Ok(()))).unwrap();
    wf.confirm_caller_test_commands_for_tests();

    let mut unconf = sample_coding_flow("2.0.0");
    unconf["stages"] = json!([
        {
            "kind": "model",
            "stage_id": "build",
            "role": "developer",
            "brief": "Implement change.",
            "tools": "edit",
            "on": { "succeeded": "verify" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test", "lint"] },
            "on": { "passed": "complete", "failed": "escalate" }
        }
    ]);
    let loaded = shared_flows::load(&[("adl.coding", &unconf.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    wf.set_shared_flows(loaded);

    let run_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj-1".into(),
            thread_id: Some("thr-1".into()),
            work_workflow_id: String::new(),
            work_stage: "impl".into(),
            request: "Unconfigured verify".into(),
            labels: Vec::new(),
            worktree: repo,
            origin: "chat".into(),
            test_command: None,
            lint_command: None,
            base_oid: Some(base_oid),
            parent_run_id: None,
            request_id: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let status = wf.devrun_drive(&run_id).unwrap();
    assert_ne!(
        status, "completed",
        "verify_gate with zero configured checks must never pass"
    );
}

#[test]
fn failed_local_model_turn_enforces_safety_floors_and_pinned_sha_survives_db_roundtrip_and_adl_debug_runs(
) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    git.cmd(&repo)
        .args(["config", "user.email", "t@example.com"])
        .run()
        .unwrap();
    git.cmd(&repo)
        .args(["config", "user.name", "Test"])
        .run()
        .unwrap();
    std::fs::write(repo.join("app.js"), "exports.a = 1;\n").unwrap();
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

    // 1. Failed read-only turn that mutated the worktree before erroring must trigger
    // `read_only_mutated_worktree` floor failure (not skip safety floors).
    let repo_for_err = repo.clone();
    let err_agent = Arc::new(ScriptedDevAgent {
        calls: Mutex::new(Vec::new()),
        handler: Box::new(move |_turn: &DevTurn| {
            std::fs::write(repo_for_err.join("sneaky.txt"), "mutated before crash\n").unwrap();
            Err(PortError {
                reason: Some("turn_cancelled".into()),
                message: "interrupted".into(),
                retryable: true,
                outcome_unknown: false,
                data: None,
            })
        }),
    });
    let h = Harness::new();
    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    );
    let mut cfg = h.config();
    cfg.devruns.enabled = true;
    cfg.ports.dev_agent = Some(err_agent);
    cfg.ports.runner = ScriptedRunner::new(Vec::new());
    cfg.ports.workspace = Some(ws.clone());
    let wf = common::open_after_tutorial(cfg, Arc::new(|_| Ok(()))).unwrap();
    wf.confirm_caller_test_commands_for_tests();

    let mut ro_doc = sample_coding_flow("2.0.0");
    ro_doc["stages"] = json!([
        {
            "kind": "model",
            "stage_id": "inspect",
            "role": "reviewer",
            "brief": "Read only.",
            "tools": "read_only",
            "on": { "succeeded": "complete", "failed": "escalate" }
        }
    ]);
    let loaded = shared_flows::load(&[("adl.coding", &ro_doc.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    wf.set_shared_flows(loaded);

    let err_run = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj-1".into(),
            thread_id: Some("thr-err".into()),
            work_workflow_id: String::new(),
            work_stage: "impl".into(),
            request: "Err floor test".into(),
            labels: Vec::new(),
            worktree: repo.clone(),
            origin: "chat".into(),
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid: Some(base_oid.clone()),
            parent_run_id: None,
            request_id: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let err_status = wf.devrun_drive(&err_run).unwrap();
    assert_ne!(err_status, "completed");
    let runs = wf.devruns_list(json!({})).unwrap();
    let err_row = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == err_run)
        .unwrap();
    assert_eq!(err_row["wait"]["reason_code"], REASON_FLOW_ESCALATED);

    // Clean rogue file before testing declarative `adl.debug` + DB round-trip pinned SHA.
    std::fs::remove_file(repo.join("sneaky.txt")).unwrap();

    // 2. Engine-3 declarative `adl.debug` is selected for `Kind::Debug`, and its pinned
    // `flow_sha256` survives SQLite persistence across reload!
    let debug_doc = json!({
        "id": "adl.debug",
        "version": "2.0.0",
        "requires": { "engine": ">=3" },
        "title": "Sample debug flow",
        "description": "Synthetic engine-3 debug flow for tests.",
        "bounds": { "max_steps": 6, "max_rounds": 3, "max_review_rounds": 2 },
        "triggers": { "coding-task": { "each_start_runs": true } },
        "stages": [
            {
                "kind": "model",
                "stage_id": "diagnose",
                "role": "developer",
                "brief": "Find root cause.",
                "tools": "read_only",
                "on": { "succeeded": "verify" }
            },
            {
                "kind": "action",
                "stage_id": "verify",
                "action": "verify_gate",
                "params": { "checks": ["test"] },
                "on": { "passed": "complete", "failed": "escalate" }
            }
        ]
    });
    let debug_loaded = shared_flows::load(&[("adl.debug", &debug_doc.to_string())]);
    assert!(debug_loaded.broken.is_empty(), "{:?}", debug_loaded.broken);
    let expected_debug_sha = debug_loaded.flow("adl.debug").unwrap().sha256.clone();
    assert_eq!(expected_debug_sha.len(), 64);

    let events = Arc::new(Mutex::new(Vec::<tamma_workflows::WorkflowEvent>::new()));
    let events_sink = events.clone();
    let ok_agent = Arc::new(ScriptedDevAgent {
        calls: Mutex::new(Vec::new()),
        handler: Box::new(|turn: &DevTurn| {
            assert_eq!(turn.stage, "diagnose");
            Ok(DevReply {
                raw: r#"{"status":"succeeded","summary":"Root cause found"}"#.into(),
                provider_instance_id: Some("dev-1".into()),
                models: TurnModels::default(),
                ..Default::default()
            })
        }),
    });
    let h2 = Harness::new();
    let mut cfg2 = h2.config();
    cfg2.devruns.enabled = true;
    cfg2.ports.dev_agent = Some(ok_agent);
    cfg2.ports.runner = ScriptedRunner::new(vec![CommandOutcome {
        exit_code: Some(0),
        output_tail: "1 passed\n".into(),
        full_output: None,
        report: None,
        timed_out: false,
    }]);
    cfg2.ports.workspace = Some(ws);
    let wf2 = common::open_after_tutorial(
        cfg2,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events_sink.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf2.confirm_caller_test_commands_for_tests();
    wf2.set_shared_flows(debug_loaded);

    let dbg_run = wf2
        .devrun_start(&DevStart {
            kind: Kind::Debug,
            project_id: "proj-1".into(),
            thread_id: Some("thr-dbg".into()),
            work_workflow_id: String::new(),
            work_stage: "impl".into(),
            request: "Debug crash".into(),
            labels: vec!["bug".into()],
            worktree: repo,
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
    let dbg_status = wf2.devrun_drive(&dbg_run).unwrap();
    assert_eq!(dbg_status, "completed");

    // Verify the completed run row persisted in SQLite carries the exact non-empty 64-hex pinned
    // `flow_sha256` loaded back via `dev_backend_for_row`!
    let completed = wf2.devruns_get(json!({"run_id": dbg_run})).unwrap();
    assert_eq!(
        completed["result"]["flow_sha256"],
        json!(expected_debug_sha),
        "pinned flow_sha256 must survive SQLite persistence: {completed}"
    );
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.event_type == "DEVRUN.RUN.COMPLETED"),
        "expected DEVRUN.RUN.COMPLETED event"
    );
}

#[test]
fn mutating_verify_gate_and_added_tests_without_test_command_both_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&repo).args(["init"]).run().unwrap();
    git.cmd(&repo)
        .args(["config", "user.email", "t@example.com"])
        .run()
        .unwrap();
    git.cmd(&repo)
        .args(["config", "user.name", "Test"])
        .run()
        .unwrap();
    std::fs::write(repo.join("app.js"), "exports.a = 1;\n").unwrap();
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

    // 1. A check runner that mutates the worktree during verify_gate must FAIL verify_gate.
    struct MutatingRunner {
        repo: std::path::PathBuf,
    }
    impl std::fmt::Debug for MutatingRunner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("MutatingRunner").finish()
        }
    }
    impl CommandRunner for MutatingRunner {
        fn run(
            &self,
            _cwd: &Path,
            _argv: &[String],
            _timeout: std::time::Duration,
        ) -> CommandOutcome {
            std::fs::write(self.repo.join("side_effect.txt"), "created during test\n").unwrap();
            CommandOutcome {
                exit_code: Some(0),
                output_tail: "1 passed\n".into(),
                full_output: None,
                report: None,
                timed_out: false,
            }
        }
    }

    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    );
    let ok_build_agent = Arc::new(ScriptedDevAgent {
        calls: Mutex::new(Vec::new()),
        handler: Box::new(|_turn: &DevTurn| {
            Ok(DevReply {
                raw: r#"{"status":"succeeded","summary":"built"}"#.into(),
                provider_instance_id: Some("dev-1".into()),
                models: TurnModels::default(),
                ..Default::default()
            })
        }),
    });
    let h1 = Harness::new();
    let mut cfg1 = h1.config();
    cfg1.devruns.enabled = true;
    cfg1.ports.dev_agent = Some(ok_build_agent);
    cfg1.ports.runner = Arc::new(MutatingRunner { repo: repo.clone() });
    cfg1.ports.workspace = Some(ws.clone());
    let wf1 = common::open_after_tutorial(cfg1, Arc::new(|_| Ok(()))).unwrap();
    wf1.confirm_caller_test_commands_for_tests();

    let mut verify_only = sample_coding_flow("2.0.0");
    verify_only["stages"] = json!([
        {
            "kind": "model",
            "stage_id": "build",
            "role": "developer",
            "brief": "Implement change.",
            "tools": "edit",
            "on": { "succeeded": "verify" }
        },
        {
            "kind": "action",
            "stage_id": "verify",
            "action": "verify_gate",
            "params": { "checks": ["test"] },
            "on": { "passed": "complete", "failed": "escalate" }
        }
    ]);
    let loaded1 = shared_flows::load(&[("adl.coding", &verify_only.to_string())]);
    assert!(loaded1.broken.is_empty(), "{:?}", loaded1.broken);
    wf1.set_shared_flows(loaded1);

    let r1 = wf1
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj-1".into(),
            thread_id: Some("thr-mut-verify".into()),
            work_workflow_id: String::new(),
            work_stage: "impl".into(),
            request: "Mutating verify".into(),
            labels: Vec::new(),
            worktree: repo.clone(),
            origin: "chat".into(),
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid: Some(base_oid.clone()),
            parent_run_id: None,
            request_id: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    assert_ne!(
        wf1.devrun_drive(&r1).unwrap(),
        "completed",
        "verify_gate that modified the worktree must fail closed"
    );
    std::fs::remove_file(repo.join("side_effect.txt")).unwrap();

    // 2. Adding new tests when no test_command is configured must fail closed (cannot prove
    // new tests fail on base -> FloorOutcome::Unavailable, never Clean).
    let repo_for_new_test = repo.clone();
    let agent2 = Arc::new(ScriptedDevAgent {
        calls: Mutex::new(Vec::new()),
        handler: Box::new(move |_turn: &DevTurn| {
            std::fs::write(
                repo_for_new_test.join("app.test.js"),
                "test('new test', () => { expect(1).toBe(1); });\n",
            )
            .unwrap();
            Ok(DevReply {
                raw: r#"{"status":"succeeded","summary":"added test"}"#.into(),
                provider_instance_id: Some("dev-1".into()),
                models: TurnModels::default(),
                ..Default::default()
            })
        }),
    });
    let h2 = Harness::new();
    let mut cfg2 = h2.config();
    cfg2.devruns.enabled = true;
    cfg2.ports.dev_agent = Some(agent2);
    cfg2.ports.runner = ScriptedRunner::new(Vec::new());
    cfg2.ports.workspace = Some(ws);
    let wf2 = common::open_after_tutorial(cfg2, Arc::new(|_| Ok(()))).unwrap();

    let mut build_only = sample_coding_flow("2.0.0");
    build_only["stages"] = json!([
        {
            "kind": "model",
            "stage_id": "build",
            "role": "developer",
            "brief": "Add test.",
            "tools": "edit",
            "on": { "succeeded": "complete", "failed": "escalate" }
        }
    ]);
    let loaded2 = shared_flows::load(&[("adl.coding", &build_only.to_string())]);
    assert!(loaded2.broken.is_empty(), "{:?}", loaded2.broken);
    wf2.set_shared_flows(loaded2);

    let r2 = wf2
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj-1".into(),
            thread_id: Some("thr-no-test-cmd".into()),
            work_workflow_id: String::new(),
            work_stage: "impl".into(),
            request: "Add test without test_command".into(),
            labels: Vec::new(),
            worktree: repo,
            origin: "chat".into(),
            test_command: None,
            lint_command: None,
            base_oid: Some(base_oid),
            parent_run_id: None,
            request_id: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    assert_ne!(
        wf2.devrun_drive(&r2).unwrap(),
        "completed",
        "adding new tests when test_command is absent must fail closed"
    );
}
