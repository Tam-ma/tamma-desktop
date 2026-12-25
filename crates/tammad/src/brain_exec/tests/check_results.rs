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
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        accepts_action_outcomes: Vec::new(),
        prompt: None,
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
        skill: None,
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
                checks: vec![],
            },
            "governance.denied",
        ),
        (
            ExactCall::GitAction {
                action_key: "sync".into(),
                base_ref: None,
                allow_detached: None,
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

    let held = workflow_error(tamma_brain_client::BrainClientError::Api {
        status: 409,
        code: Some(tamma_brain_client::protocol::ErrorCode::WorkflowNotAvailable),
        message: "server internal reason must not replace plain copy".into(),
        retry_after_ms: None,
    });
    assert_eq!(held.stable_code(), Some("WORKFLOW.NOT_AVAILABLE"));
    assert_eq!(held.to_string(), "This flow is not available yet.");
    let held_code = workflow_error_code("WORKFLOW.NOT_AVAILABLE");
    assert_eq!(held_code.stable_code(), Some("WORKFLOW.NOT_AVAILABLE"));
    assert_eq!(held_code.to_string(), "This flow is not available yet.");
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
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        accepts_action_outcomes: Vec::new(),
        prompt: None,
    };
    tamma_brain_client::protocol::SubWorkflowSpawn {
        child_run_id: "coding".into(),
        child_run_token: String::new(),
        workflow_id: tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID.into(),
        role: Role::Implementer,
        depth: 1,
        directive,
        inputs: None,
        reads_stages: vec![],
        target: None,
    }
}

/// How long a test waits for a change it expects before it calls the change lost. A wait ends
/// when the change comes, so this only bounds a hung test.
const CHILD_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(60);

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
        prior.run_child("parent", coding_child("../bad/stage"), &cancellation)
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
    // The child's task says when it ends, so a child that never holds its turn fails now
    // and not at the backstop.
    let child_ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let task = tokio::task::spawn_blocking({
        let (agent, child_ended) = (agent.clone(), child_ended.clone());
        move || {
            let answer = exec.run_child("parent", coding_child(coding::DESIGN), &stop);
            child_ended.store(true, std::sync::atomic::Ordering::SeqCst);
            agent.poke();
            answer
        }
    });
    // Waits for the agent's own changes (its turn held, its turn cancelled), never a clock:
    // the backstop only ends a child whose change never comes.
    let observed = tokio::task::spawn_blocking({
        let (agent, cancel) = (agent.clone(), cancel.clone());
        move || {
            let held = agent.wait_until(CHILD_BACKSTOP, |a| {
                a.holding() || child_ended.load(std::sync::atomic::Ordering::SeqCst)
            });
            if !held || !agent.holding() {
                return false;
            }
            cancel.cancel();
            agent.wait_until(CHILD_BACKSTOP, |a| !a.cancelled().is_empty())
        }
    })
    .await
    .unwrap();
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

/// The coding backend, except that its first lookup once armed cancels the cycle: the lookup
/// comes after the child's approval and before its row exists, so the cancel lands between the
/// spawn and the row every time.
use tamma_workflows::devruns::DevBackend;

#[derive(Debug)]
struct CancelAtLookup {
    inner: tamma_workflows::devruns::LocalBackend,
    armed: std::sync::Mutex<Option<CancellationToken>>,
}

impl DevBackend for CancelAtLookup {
    fn kind(&self) -> tamma_workflows::devruns::Kind {
        if let Some(cancel) = self.armed.lock().unwrap().take() {
            cancel.cancel();
        }
        self.inner.kind()
    }
    fn workflow_id(&self) -> &'static str {
        self.inner.workflow_id()
    }
    fn engine(&self) -> &'static str {
        self.inner.engine()
    }
    fn start(
        &self,
        run_id: &str,
        ctx: &tamma_workflows::requirements::RunContext,
        spec: &tamma_workflows::devruns::StartSpec,
        now_ms: i64,
    ) -> tamma_workflows::Result<tamma_workflows::devruns::DevAdvance> {
        self.inner.start(run_id, ctx, spec, now_ms)
    }
    fn next_step(
        &self,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &tamma_workflows::devruns::StepReceipt,
        now_ms: i64,
    ) -> tamma_workflows::Result<tamma_workflows::devruns::DevAdvance> {
        self.inner
            .next_step(token, step_seq, stage_id, receipt, now_ms)
    }
    fn respond(
        &self,
        token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        answered_by: Option<&str>,
        now_ms: i64,
    ) -> tamma_workflows::Result<tamma_workflows::devruns::DevAdvance> {
        self.inner
            .respond(token, wait_id, choice, answer, answered_by, now_ms)
    }
    fn cancel(&self, token: &str) -> tamma_workflows::Result<tamma_workflows::devruns::DevAdvance> {
        self.inner.cancel(token)
    }
}

/// The issue cycle is cancelled after it spawned a coding child and before the child's row
/// exists: the child never starts, and the cycle is told it was cancelled
/// (`BrainClientError::Cancelled`), not that the child failed (`DEVRUN.CHILD.STOPPED` as a
/// protocol error, which marked the cycle failed) (#1193).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cycle_cancelled_before_its_coding_childs_row_exists_ends_cancelled() {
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
    let cancel = CancellationToken::new();
    let backend = Arc::new(CancelAtLookup {
        inner: LocalBackend {
            kind: Kind::Coding,
            wait_secs: 60,
            review_round_cap: coding::DEFAULT_REVIEW_ROUND_CAP,
        },
        armed: std::sync::Mutex::new(None),
    });
    wf.set_dev_brain(backend.clone());
    assert!(exec.takes_child(tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID));
    *backend.armed.lock().unwrap() = Some(cancel.clone());

    let stop = cancel.clone();
    let answer = tokio::task::spawn_blocking(move || {
        exec.run_child("parent", coding_child(coding::DESIGN), &stop)
    })
    .await
    .unwrap();
    assert!(
        backend.armed.lock().unwrap().is_none(),
        "the cancel came at the child's lookup"
    );
    assert!(
        matches!(answer, Err(tamma_brain_client::BrainClientError::Cancelled)),
        "{answer:?}"
    );
    assert!(wf.devruns_list(json!({"open_only":false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(agent.calls().is_empty());
}
