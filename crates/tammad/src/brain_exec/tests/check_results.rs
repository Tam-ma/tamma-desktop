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
    };
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "invoice",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let turn = |tools: Vec<String>, max_turns| ExactCall::ProviderTurn {
        role: Role::Reviewer,
        tier: ModelTier::Balanced,
        allowed_tools: tools,
        max_turns,
    };
    let mcp = |tool: &str| ExactCall::McpTool {
        server: "github".into(),
        tool: tool.into(),
        args_schema_ref: "fixture".into(),
    };
    for (call, note) in [
        (turn(vec![], 0), "provider_turn.invalid_turn_budget"),
        (
            turn(vec![String::new()], 1),
            "provider_turn.invalid_tool_allowlist",
        ),
        (
            ExactCall::VerifyGate {
                gate_id: "checks".into(),
                required_checks: vec![],
            },
            "governance.denied",
        ),
        (
            ExactCall::GitAction {
                action_key: "sync".into(),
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
    let directive = StepDirective {
        step_id: "collect".into(),
        step_seq: 1,
        stage_id: "intake".into(),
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
    };
    let child = tamma_brain_client::protocol::SubWorkflowSpawn {
        child_run_id: "coding".into(),
        child_run_token: String::new(),
        workflow_id: DESKTOP_CODING_WORKFLOW_ID.into(),
        role: Role::Implementer,
        depth: 1,
        directive,
    };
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
