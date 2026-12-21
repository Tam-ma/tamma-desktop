use super::*;
use tamma_brain_client::protocol::{ModelTier, StepDirective};
use tokio_util::sync::CancellationToken;

#[test]
fn rejected_calls_leave_no_approval_for_the_delivery_step() {
    let exec = DaemonExecutor::new(
        None,
        None,
        Weak::new(),
        None,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let directive = StepDirective {
        step_id: "review".into(),
        step_seq: 1,
        stage_id: "review".into(),
        pack_version: "p@1".into(),
        workflow_version: "1".into(),
        role: Role::Reviewer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: String::new(),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        v3: Default::default(),
    };
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "invoice",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let turn = |tools: Vec<String>, max_turns: Option<u16>| ExactCall::ProviderTurn {
        role: Role::Reviewer,
        tier: ModelTier::Balanced,
        allowed_tools: tools,
        max_turns,
        timeout_ms: None,
    };
    let mcp = |tool: &str| ExactCall::McpTool {
        server: "github".into(),
        tool: tool.into(),
        args_schema_ref: "fixture".into(),
    };
    for (call, note) in [
        (turn(vec![], Some(0)), "provider_turn.invalid_turn_budget"),
        (
            turn(vec![String::new()], Some(1)),
            "provider_turn.invalid_tool_allowlist",
        ),
        (
            ExactCall::VerifyGate {
                gate_id: "checks".into(),
                required_checks: vec![],
                checks: Vec::new(),
            },
            "governance.denied",
        ),
        (
            ExactCall::GitAction {
                action_key: "sync".into(),
                allow_detached: None,
                base_ref: None,
            },
            "governance.denied",
        ),
        (mcp("get_pull_request_diff"), "mcp_tool.not_approved"),
        (mcp("unknown"), "mcp_tool.not_approved"),
    ] {
        exec.delivery.lock().unwrap().approved = true;
        let report = exec.execute(&ctx, &call);
        assert_eq!(report.status, CallStatus::Blocked);
        assert_eq!(report.note.as_deref(), Some(note));
        assert!(!exec.delivery.lock().unwrap().approved);
    }
    exec.delivery.lock().unwrap().approved = true;
    crate::test_support::poison(&exec.delivery);
    assert_eq!(
        exec.execute(&ctx, &mcp("unknown")).status,
        CallStatus::Blocked
    );
    assert!(
        !exec
            .delivery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .approved
    );
    cancel.cancel();
    let report = exec.execute(&ctx, &mcp("get_pull_request_diff"));
    assert_eq!(report.status, CallStatus::Failed);
    assert_eq!(report.note.as_deref(), Some("cancelled"));
}

#[test]
fn verification_chooses_the_argv_for_the_checkout_and_check_family() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert_eq!(check_command(root, "tests"), None);
    assert_eq!(check_command(root, "lint"), None);
    assert_eq!(check_command(root, "other"), None);
    for (manifest, tests, lint) in [
        ("package.json", vec!["pnpm", "test"], vec!["pnpm", "lint"]),
        (
            "Cargo.toml",
            vec!["cargo", "test", "--quiet"],
            vec!["cargo", "clippy", "--quiet", "--", "-D", "warnings"],
        ),
    ] {
        std::fs::write(root.join(manifest), "").unwrap();
        let (explicit_test, explicit_lint) = if manifest == "Cargo.toml" {
            ("cargo_test", "cargo_clippy")
        } else {
            ("pnpm_test", "pnpm_lint")
        };
        for (name, family, argv) in [
            ("tests", "tests", &tests),
            (explicit_test, "tests", &tests),
            ("lint", "lint", &lint),
            (explicit_lint, "lint", &lint),
        ] {
            let (actual_family, command) = check_command(root, name).unwrap();
            assert_eq!(actual_family, family);
            assert_eq!(&command, argv);
        }
    }
}

#[test]
fn an_unattached_executor_cannot_supply_a_coding_child_completion_proof() {
    use tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID;
    let exec = DaemonExecutor::new(
        None,
        None,
        Weak::new(),
        None,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    assert!(!exec.takes_child(DESKTOP_CODING_WORKFLOW_ID));
    assert!(!exec.takes_child("desktop-debug"));
    let child = coding_child("intake");
    let err = exec
        .run_child("parent", child, &CancellationToken::new())
        .unwrap_err();
    assert!(matches!(
        err,
        tamma_brain_client::BrainClientError::NoWorkspace
    ));
    let shown = workflow_error(err);
    assert_eq!(shown.stable_code(), Some("TAMMA_AI.NO_WORKSPACE"));
}

/// A coding child whose first step carries a v3 call field the child runtime would drop is
/// refused (the driver asks before any child starts). A child halted on a later step it
/// cannot run fails its parent as `UnsupportedStep` and withdraws the change's approval; any
/// other child failure stays a protocol error. A run that stopped as unsupported shows why.
#[test]
fn coding_children_the_runtime_cannot_run_are_refused_and_the_stop_is_explained() {
    let exec = DaemonExecutor::new(
        None,
        None,
        Weak::new(),
        None,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let plain = coding_child("implement");
    assert!(!exec.refuses_child(&plain));
    // A v3 call field, a v3-only call kind, or a v3 step limit: each alone refuses the child.
    let mut based = plain.clone();
    based.directive.exact_calls = vec![ExactCall::GitAction {
        action_key: "push".into(),
        allow_detached: None,
        base_ref: Some("origin/release".into()),
    }];
    let mut probing = plain.clone();
    probing.directive.exact_calls = vec![serde_json::from_value(
        serde_json::json!({"type": "project_probe", "probes": ["git_status"]}),
    )
    .unwrap()];
    let mut limited = plain;
    limited.directive.v3.timeout_ms = Some(60_000);
    for child in [&based, &probing, &limited] {
        assert!(exec.refuses_child(child), "{:?}", child.directive);
    }

    exec.delivery.lock().unwrap().approved = true;
    let later = tamma_workflows::WorkflowError::coded(
        tamma_core::ErrorCode::InvalidRequest,
        tamma_core::error::CHILD_UNSUPPORTED_STEP,
        "m",
    );
    assert!(matches!(
        exec.child_failed(&later),
        tamma_brain_client::BrainClientError::UnsupportedStep
    ));
    assert!(!exec.delivery.lock().unwrap().approved);
    exec.delivery.lock().unwrap().approved = true;
    let lost = tamma_workflows::WorkflowError::coded(
        tamma_core::ErrorCode::Conflict,
        "DEVRUN.CHILD.LOST",
        "m",
    );
    assert!(matches!(
        exec.child_failed(&lost),
        tamma_brain_client::BrainClientError::Protocol(ref m) if m.contains("DEVRUN.CHILD.LOST")
    ));
    assert!(exec.delivery.lock().unwrap().approved);

    // A run that ended as unsupported is shown with that reason, not as plain "Tamma AI".
    let shown = workflow_error_code("BRAIN.UNSUPPORTED_STEP");
    assert_eq!(shown.stable_code(), Some("TAMMA_AI.UNSUPPORTED_STEP"));
    assert_eq!(
        shown.to_string(),
        tamma_brain_client::BrainClientError::UnsupportedStep.to_string()
    );
}

#[test]
fn a_fresh_seat_keeps_unknown_runs_local_and_validates_planning_input() {
    use tamma_workflows::devruns::{DevBackend, Kind};
    use tamma_workflows::service::{CellRunPresence, CloudPlanner};
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let exec = DaemonExecutor::new(None, None, Weak::new(), None, pids.clone());
    assert!(!format!("{exec:?}").contains("delivery"));
    let service = Arc::new(
        tamma_brain_client::BrainService::open(
            tamma_brain_client::BrainConfig::new(temp.path().into()),
            Arc::new(exec),
        )
        .unwrap(),
    );
    let planner = ChatPlanner {
        service: service.clone(),
        workflows: Weak::new(),
        hub: None,
        runtime: runtime.handle().clone(),
        agent_pids: pids,
        shutdown: CancellationToken::new(),
    };
    assert!(!planner.enabled().unwrap());
    assert!(matches!(
        planner.cell_run_presence("never-started").unwrap(),
        CellRunPresence::Unknown
    ));
    for text in ["", "  \t"] {
        assert!(planner.validate_request(text).is_err());
    }
    use tamma_brain_client::protocol::limits::{MAX_SUMMARY_CHARS, MAX_TITLE_CHARS};
    let limit = MAX_TITLE_CHARS + MAX_SUMMARY_CHARS;
    assert!(planner.validate_request(&"é".repeat(limit)).is_ok());
    assert!(planner.validate_request(&"é".repeat(limit + 1)).is_err());
    use tamma_workflows::requirements::RequirementsBackend;
    let intake = crate::brain_requirements::BrainRequirements {
        service: service.clone(),
        runtime: runtime.handle().clone(),
    };
    assert_eq!(format!("{intake:?}"), "BrainRequirements");
    assert_eq!(intake.workflow_id(), "desktop-requirements");
    assert_eq!(intake.engine(), "brain");
    assert!(!intake.available());
    assert!(intake.active(Some("fixture-thread")).unwrap().is_none());
    for kind in [Kind::Coding, Kind::Debug] {
        let driver = crate::brain_devruns::BrainDev {
            kind,
            service: service.clone(),
            runtime: runtime.handle().clone(),
        };
        assert_eq!(
            format!("{driver:?}"),
            format!("BrainDev {{ kind: {kind:?} }}")
        );
        assert_eq!(driver.kind(), kind);
        assert_eq!(driver.engine(), "brain");
        let expected = match kind {
            Kind::Coding => "desktop-coding",
            Kind::Debug => "desktop-debug",
        };
        assert_eq!(driver.workflow_id(), expected);
        assert!(!driver.available());
        assert!(driver.active(Some("fixture-thread")).unwrap().is_none());
    }
}

fn coding_child(stage: &str) -> tamma_brain_client::protocol::SubWorkflowSpawn {
    let directive = StepDirective {
        step_id: "collect".into(),
        step_seq: 1,
        stage_id: stage.into(),
        pack_version: "p".into(),
        workflow_version: "1".into(),
        role: Role::Implementer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: String::new(),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 0,
        directive_hash: String::new(),
        expires_at_ms: 0,
        watermark_id: String::new(),
        v3: Default::default(),
    };
    tamma_brain_client::protocol::SubWorkflowSpawn {
        child_run_id: "coding".into(),
        child_run_token: String::new(),
        workflow_id: tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID.into(),
        role: Role::Implementer,
        depth: 1,
        directive,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_the_parent_cancels_its_active_coding_child() {
    use serde_json::json;
    use tamma_workflows::devruns::{coding, stages::ScriptedDevAgent, Kind, LocalBackend};
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let agent = ScriptedDevAgent::new();
    cfg.workflows.devruns.enabled = true;
    cfg.workflows.requirements.gate_work = false;
    cfg.workflows.ports.dev_agent = Some(agent.clone());
    let wf_dir = cfg.workflows.dir.clone();
    tamma_workflows::tutorial::testing::seed_finished(&wf_dir).unwrap();
    let wf = Arc::new(Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value":100}), "desktop")
        .unwrap();
    let parent = wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"billing","brief":"Check invoice totals","dry_run":true,"wait":false}), "desktop").unwrap();
    let id = parent["workflow_id"].as_str().unwrap().to_owned();
    let work = WorkflowRow {
        workflow_id: id.clone(),
        definition_id: "adl.issue-to-pr".into(),
        definition_version: 1,
        project_id: "billing".into(),
        issue_id: String::new(),
        correlation_id: id.clone(),
        status: parent["status"].as_str().unwrap().into(),
        generation: parent["generation"].as_i64().unwrap(),
        dry_run: true,
        graph: Vec::new(),
        stage_index: 0,
        params: json!({"brief":"Check invoice totals"}),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: tamma_core::now_rfc3339(),
        updated_at: tamma_core::now_rfc3339(),
    };
    let exec = Arc::new(DaemonExecutor::new(
        None,
        None,
        Arc::downgrade(&wf),
        Some(work),
        pids,
    ));
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    exec.worktree.set(checkout).unwrap();
    assert!(exec.takes_child(tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID));
    let cancel = CancellationToken::new();
    let prior = exec.clone();
    let cancellation = cancel.clone();
    let invalid = tokio::task::spawn_blocking(move || {
        prior.run_child("parent", coding_child("unknown-stage"), &cancellation)
    })
    .await
    .unwrap()
    .unwrap_err();
    assert!(
        invalid.to_string().contains("DEVRUN.CHILD.PROTOCOL"),
        "{invalid}"
    );
    assert!(wf.devruns_list(json!({})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .is_empty());

    // The first child step is held in the agent until the cancellation reaches its stored row.
    wf.set_dev_brain(Arc::new(LocalBackend {
        kind: Kind::Coding,
        wait_secs: 60,
        review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
    }));
    agent.hold(coding::DESIGN);
    let stop = cancel.clone();
    let task = tokio::task::spawn_blocking(move || {
        exec.run_child("parent", coding_child(coding::DESIGN), &stop)
    });
    let observed = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !agent.holding() && !task.is_finished() {
            tokio::task::yield_now().await;
        }
        if !agent.holding() {
            return false;
        }
        cancel.cancel();
        while agent.cancelled().is_empty() {
            tokio::task::yield_now().await;
        }
        true
    })
    .await
    .unwrap_or(false);
    cancel.cancel();
    agent.release();
    let answer = task.await.unwrap();
    assert!(observed, "child never reached cancellation: {answer:?}");
    assert_eq!(
        answer.unwrap().outcome,
        tamma_brain_client::protocol::ChildOutcome::Halted
    );
    let runs = wf.devruns_list(json!({"open_only":false})).unwrap();
    let row = &runs["runs"][0];
    assert_eq!(row["work_workflow_id"], id);
    assert_eq!(row["status"], "cancelled");
    assert_eq!(agent.calls().len(), 1);
}

#[test]
fn cloud_start_reuses_the_request_key_for_the_same_persisted_continuation() {
    let outputs =
        serde_json::json!({"review":{"continuations":2}, "design":{"continuations":1}, "draft":{}});
    let stages = outputs.as_object().unwrap();
    for (stage, key) in [
        ("review", "run:c2"),
        ("design", "run:c1"),
        ("draft", "run"),
        ("absent", "run"),
    ] {
        assert_eq!(cloud_request_id("run", stages, stage), key);
    }
}
