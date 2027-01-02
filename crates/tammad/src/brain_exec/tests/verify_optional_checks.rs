//! Benchmark cmp5 (setup 3, full Brain): the cell's verify step asks for
//! `["build", "test", "lint"]` (`DesktopCyclePolicy`). gridcalc is a Node package with no build
//! step, so no `build_command` was set and no default build applies: the gate answered
//! `verify_gate.unknown_check`, the cell turned the blocked receipt into a wait for a person,
//! and the run sat at verify until it timed out. A build the project does not have is now
//! reported as not configured and skipped; the tests still have to run and pass.

use super::triage_run::world;
use super::*;
use serde_json::json;
use tamma_brain_client::protocol::{ModelTier, StepDirective};
use tokio_util::sync::CancellationToken;

/// A Node project (no build script) and a run whose confirmed checks are `test` and `lint`.
async fn verify(params: Value, checks: &[&str]) -> (CallOutcome, bool, String) {
    verify_in(params, checks, |_| {}).await.0
}

/// As [`verify`], with `before` run on the daemon's workflows first; also gives the worktree.
async fn verify_in(
    params: Value,
    checks: &[&str],
    before: impl FnOnce(&tamma_workflows::Workflows),
) -> ((CallOutcome, bool, String), tempfile::TempDir) {
    let w = world().await;
    w.wf.governance_action_override_set(
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
        "desktop",
    )
    .unwrap();
    before(&w.wf);
    let base = w.executor("acme/gridcalc#9");
    let mut row = base.workflow.clone().unwrap();
    for (key, value) in params.as_object().unwrap() {
        row.params[key] = value.clone();
    }
    let tmp = tempfile::tempdir().unwrap();
    let wt = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"scripts":{"test":"node t.js","lint":"eslint ."}}"#,
    )
    .unwrap();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(wt.clone()),
        Arc::downgrade(&w.wf),
        Some(row),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt).unwrap();
    let directive = StepDirective {
        step_id: "verify".into(),
        step_seq: 4,
        stage_id: "verify".into(),
        pack_version: "tamma-elsa@1.0.0".into(),
        workflow_version: "desktop-issue-cycle@5".into(),
        role: Role::Tester,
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
        prompt: None,
    };
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-verify",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::VerifyGate {
        gate_id: "verify".into(),
        required_checks: checks.iter().map(|s| (*s).to_owned()).collect(),
        checks: vec![],
    };
    // Explicit test-fixture opt-in for unsandboxed `world()` runners (Linux CI without user
    // namespaces, Windows, or sandbox-less test worlds).
    let _approver = {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = stop.clone();
        let wf_bg = w.wf.clone();
        let wid = exec
            .workflow
            .as_ref()
            .map(|r| r.workflow_id.clone())
            .unwrap_or_default();
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(inbox) = wf_bg.task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                {
                    if let Some(tasks) = inbox["tasks"].as_array() {
                        for t in tasks {
                            if t["subject"]["computer_only"] == true
                                && matches!(
                                    t["action_key"].as_str(),
                                    Some(
                                        "test.run"
                                            | "test.run.unsandboxed_modified"
                                            | "shell.run.local"
                                    )
                                )
                            {
                                if let (Some(tid), Some(rev)) =
                                    (t["task_id"].as_str(), t["revision"].as_i64())
                                {
                                    let _ = wf_bg.task_respond(
                                        json!({
                                            "task_id": tid,
                                            "expected_revision": rev,
                                            "command_id": format!("win-check-{tid}"),
                                            "response": "accept",
                                            "wait": false
                                        }),
                                        "local:test",
                                    );
                                }
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        struct StopOnDrop(
            Arc<std::sync::atomic::AtomicBool>,
            Option<std::thread::JoinHandle<()>>,
        );
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(h) = self.1.take() {
                    let _ = h.join();
                }
            }
        }
        StopOnDrop(stop, Some(handle))
    };
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
    let report = outcome
        .artifacts
        .first()
        .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
        .unwrap_or_default();
    let verified = exec.delivery.lock().unwrap().verified;
    ((outcome, verified, report), tmp)
}

fn node_checks(test: &[&str]) -> Value {
    json!({
        "test_command": test,
        "lint_command": ["true", "lint"],
        "confirmed_commands": [test, ["true", "lint"]],
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_with_no_build_step_passes_verify_on_its_tests_and_lint() {
    let (outcome, verified, report) =
        verify(node_checks(&["true", "test"]), &["build", "test", "lint"]).await;
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None),
        "{report}"
    );
    assert_eq!(
        (outcome.tests_passed, outcome.lint_passed),
        (Some(true), Some(true))
    );
    assert!(verified, "the tests and lint ran and passed");
    assert!(report.contains("build: not configured"), "{report}");
    assert!(!report.contains("build: pass"), "{report}");
    assert!(report.contains("test: pass"), "{report}");
    assert!(report.contains("lint: pass"), "{report}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_test_still_needs_revision_when_there_is_no_build_step() {
    let (outcome, verified, report) =
        verify(node_checks(&["false"]), &["build", "test", "lint"]).await;
    assert_eq!(outcome.status, CallStatus::NeedsRevision, "{report}");
    assert_eq!(outcome.tests_passed, Some(false));
    assert!(!verified);
    assert!(report.contains("test: fail"), "{report}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_the_project_cannot_name_still_blocks() {
    // A check name the cell invents has no command and no default: it blocks, build or not.
    for checks in [
        &["build", "test", "coverage"][..],
        &["coverage"],
        &["deploy"],
    ] {
        let (outcome, verified, _) = verify(node_checks(&["true", "test"]), checks).await;
        assert_eq!(
            (outcome.status, outcome.note.as_deref()),
            (CallStatus::Blocked, Some("verify_gate.unknown_check")),
            "{checks:?}"
        );
        assert!(!verified, "{checks:?}");
    }
    // Only build is optional: a test check with nothing to run still blocks.
    let no_test = json!({
        "lint_command": ["true", "lint"],
        "confirmed_commands": [["true", "lint"]],
    });
    let (outcome, _, _) = verify(no_test, &["build", "test", "lint"]).await;
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Blocked, Some("verify_gate.unknown_check"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_command_that_is_set_but_unconfirmed_is_denied() {
    let mut params = node_checks(&["true", "test"]);
    params["build_command"] = json!(["true", "build"]);
    let (outcome, verified, _) = verify(params, &["build", "test", "lint"]).await;
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Blocked, Some("governance.denied"))
    );
    assert!(!verified);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_command_that_is_set_but_unreadable_still_blocks() {
    // Set, but not an argv: not taken for a project without a build step.
    let mut params = node_checks(&["true", "test"]);
    params["build_command"] = json!("npm run build");
    let (outcome, verified, _) = verify(params, &["build", "test", "lint"]).await;
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Blocked, Some("verify_gate.unknown_check"))
    );
    assert!(!verified);
}

/// Shepherd review of #817: a gate whose every requested check was skipped ran nothing and
/// proves nothing. It blocks, as it did before a build could be skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gate_that_ran_no_check_blocks() {
    let (outcome, verified, _) = verify(node_checks(&["true", "test"]), &["build"]).await;
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Blocked, Some("verify_gate.nothing_ran"))
    );
    assert!(!verified);
}

/// A machine whose free memory is always `available_mb`.
#[derive(Debug)]
struct Memory(u64);

impl tamma_workflows::machine::LoadSource for Memory {
    fn read(
        &self,
        volumes: &[(tamma_workflows::machine::VolumeRole, std::path::PathBuf)],
        _processes: tamma_workflows::machine::ProcessAsk,
    ) -> tamma_workflows::machine::LoadReading {
        const MB: u64 = 1024 * 1024;
        tamma_workflows::machine::LoadReading {
            cpus: 8,
            cpu_share: Ok(10.0),
            load_1m: Ok(0.5),
            memory: Ok(tamma_workflows::machine::Memory {
                total_bytes: 16_384 * MB,
                available_bytes: self.0 * MB,
            }),
            volumes: volumes
                .iter()
                .map(|(role, _)| {
                    let free = tamma_workflows::machine::VolumeFree {
                        free_bytes: 100_000 * MB,
                        total_bytes: 500_000 * MB,
                    };
                    (*role, Ok(free))
                })
                .collect(),
            busiest: Ok(Vec::new()),
        }
    }
}

/// A sample load check written for this test: under 1 GiB free the step fails
/// after the shortest wait the code allows.
const SAMPLE_CHECK: &str = r#"{
  "id": "machine.load.check",
  "version": "1.0.0",
  "requires": {"engine": ">=2", "flows": {"project.processes.stop": "^1.0"}},
  "title": "Sample load check",
  "description": "A test sample.",
  "triggers": {"person-request": {}},
  "stages": [
    {"kind": "action", "stage_id": "read", "action": "load.read",
     "params": {"top_processes": 1, "volumes": ["tamma_home"], "read_timeout_ms": 1000,
                "cpu_window_ms": 60000}},
    {"kind": "action", "stage_id": "judge", "action": "load.judge",
     "params": {"max_load_per_cpu": 4, "max_cpu_percent": 90, "min_free_memory_mb": 1024, "min_free_disk_mb": 1024,
                "max_heavy_steps": 4,
                "heavy": {"test_run": {"max": 4}, "build": {"max": 4},
                          "mutation_run": {"max": 4}, "browser": {"max": 4}},
                "checks": {"tests": "test_run"},
                "queue_wait_ms": 1000, "recheck_ms": 250,
                "on_unknown": {"cpu": "proceed", "memory": "proceed", "disk": "proceed"},
                "on_timeout": {"cpu": "proceed", "memory": "fail", "disk": "proceed",
                               "heavy_steps": "proceed"}}},
    {"kind": "action", "stage_id": "leftovers", "action": "load.leftovers",
     "params": {"flow": "project.processes.stop", "stop_on": []}},
    {"kind": "action", "stage_id": "report", "action": "load.report", "params": {}}
  ]
}"#;

fn gated(available_mb: u64) -> impl FnOnce(&tamma_workflows::Workflows) {
    move |wf| {
        let flows = tamma_workflows::shared_flows::load(&[("machine.load.check", SAMPLE_CHECK)]);
        assert!(flows.broken.is_empty(), "{:?}", flows.broken);
        wf.set_shared_flows(flows);
        wf.set_load_gate(Arc::new(Memory(available_mb)));
    }
}

/// #959: the brain's project checks are heavy steps. On a machine the load flow finds too
/// busy, the check never starts and the gate fails the step with its code; on a calm one the
/// same check runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_check_waits_for_the_load_gate_like_any_heavy_step() {
    let touch = ["touch", "check-ran"];
    let ((outcome, verified, report), wt) =
        verify_in(node_checks(&touch), &["test", "lint"], gated(10)).await;
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        // The check did not run: no failed tests, so no turn to fix them (#966 review, item 5).
        (CallStatus::Blocked, Some("verify_gate.load_gate")),
        "{report}"
    );
    assert!(!verified);
    assert!(
        !wt.path().join("check-ran").exists(),
        "a held check never starts"
    );

    let ((outcome, verified, report), wt) =
        verify_in(node_checks(&touch), &["test", "lint"], gated(8_192)).await;
    assert_eq!(outcome.status, CallStatus::Succeeded, "{report}");
    assert!(verified, "{report}");
    assert!(
        wt.path().join("check-ran").exists(),
        "a calm machine runs the check"
    );
}

/// #966 review, item 5: a check the gate turned away because Tamma is stopping did not run and
/// did not fail: the step says Tamma is stopping, so the driver sends no receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_check_the_closing_gate_turned_away_says_tamma_is_stopping() {
    let touch = ["touch", "check-ran"];
    let ((outcome, verified, report), wt) =
        verify_in(node_checks(&touch), &["test", "lint"], |wf| {
            gated(8_192)(wf);
            wf.close_load_gate();
        })
        .await;
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Failed, Some(tamma_brain_client::STOPPING)),
        "{report}"
    );
    assert!(!verified);
    assert!(!wt.path().join("check-ran").exists());
}

/// Regression: when a cloud `brain_exec::verify_gate` step is waiting on an unanswered
/// computer-only inline card with NO load gate configured, daemon shutdown (`close_load_gate`)
/// must unblock the waiting blocking thread promptly and return `STOPPING` without running
/// the check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_with_unanswered_inline_check_card_ends_brain_exec_promptly() {
    let w = world().await;
    // Dial 84 (< 85) so the unsandboxed check opens a computer-only card and waits.
    w.wf.governance_dial_set(json!({"value": 84}), "desktop")
        .unwrap();
    // Deliberately no `set_load_gate` and no auto-approver: the card stays open until shutdown.
    let base = w.executor("acme/gridcalc#10");
    let mut row = base.workflow.clone().unwrap();
    let touch = ["touch", "check-ran"];
    for (key, value) in node_checks(&touch).as_object().unwrap() {
        row.params[key] = value.clone();
    }
    let wid = row.workflow_id.clone();
    let tmp = tempfile::tempdir().unwrap();
    let wt = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"scripts":{"test":"node t.js","lint":"eslint ."}}"#,
    )
    .unwrap();
    let exec = Arc::new(DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(wt.clone()),
        Arc::downgrade(&w.wf),
        Some(row),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    ));
    exec.worktree.set(wt.clone()).unwrap();

    let exec_bg = exec.clone();
    let handle = tokio::task::spawn_blocking(move || {
        let directive = StepDirective {
            step_id: "verify".into(),
            step_seq: 4,
            stage_id: "verify".into(),
            pack_version: "tamma-elsa@1.0.0".into(),
            workflow_version: "desktop-issue-cycle@5".into(),
            role: Role::Tester,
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
            prompt: None,
        };
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-verify-shutdown",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let call = ExactCall::VerifyGate {
            gate_id: "verify".into(),
            required_checks: vec!["test".into()],
            checks: vec![],
        };
        exec_bg.execute(&ctx, &call)
    });

    // Wait until brain_exec opens its computer-only inline card.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "brain_exec never opened a computer_only inline card"
        );
        let inbox =
            w.wf.task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
        if inbox["tasks"]
            .as_array()
            .is_some_and(|t| t.iter().any(|c| c["subject"]["computer_only"] == true))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }

    // Trigger shutdown (what `daemon.shutdown()` calls) while the card is unanswered.
    w.wf.close_load_gate();

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), handle)
        .await
        .expect("brain_exec waiting on unanswered inline card must end promptly on shutdown")
        .unwrap();
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Failed, Some(tamma_brain_client::STOPPING)),
        "expected STOPPING on shutdown with unanswered card, got {outcome:?}"
    );
    assert!(
        !wt.join("check-ran").exists(),
        "unapproved check must never run on shutdown"
    );
}

/// TAM-180: Brain `verify_gate` on a host with no sandbox routes missing-sandbox checks through
/// `authorize_unconfined_check` so dial 85 runs tests, lint, and build without cards, dial 84
/// asks once per exact command for the rest of the run, and deny rules still win.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_exec_verify_gate_unconfined_follows_level_84_and_85_for_tests_lint_and_build() {
    let make_directive = || StepDirective {
        step_id: "verify".into(),
        step_seq: 4,
        stage_id: "verify".into(),
        pack_version: "tamma-elsa@1.0.0".into(),
        workflow_version: "desktop-issue-cycle@5".into(),
        role: Role::Tester,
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
        prompt: None,
    };

    let all_three_params = json!({
        "test_command": ["true", "test"],
        "lint_command": ["true", "lint"],
        "build_command": ["true", "build"],
        "confirmed_commands": [
            ["true", "test"],
            ["true", "lint"],
            ["true", "build"],
        ],
    });

    // 1. Dial 85 with no sandbox (and no `test.run.unsandboxed_modified` opt-in override):
    //    tests, lint, and build all run and pass with ZERO approval cards.
    {
        let w = world().await;
        assert!(w.hub.confining_sandbox().is_none());
        w.wf.governance_dial_set(json!({"value": 85}), "desktop")
            .unwrap();
        let base = w.executor("acme/gridcalc#85");
        let mut row = base.workflow.clone().unwrap();
        for (key, value) in all_three_params.as_object().unwrap() {
            row.params[key] = value.clone();
        }
        let wid = row.workflow_id.clone();
        let tmp = tempfile::tempdir().unwrap();
        let wt = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::write(
            wt.join("package.json"),
            r#"{"scripts":{"test":"true test","lint":"true lint","build":"true build"}}"#,
        )
        .unwrap();
        let exec = DaemonExecutor::new(
            Some(w.hub.clone()),
            Some(wt.clone()),
            Arc::downgrade(&w.wf),
            Some(row),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        exec.worktree.set(wt).unwrap();
        let directive = make_directive();
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-verify-85",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let call = ExactCall::VerifyGate {
            gate_id: "verify".into(),
            required_checks: vec!["test".into(), "lint".into(), "build".into()],
            checks: vec![],
        };
        let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
        let report = outcome
            .artifacts
            .first()
            .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
            .unwrap_or_default();
        assert_eq!(outcome.status, CallStatus::Succeeded, "{report}");
        assert_eq!(outcome.tests_passed, Some(true), "{report}");
        assert_eq!(outcome.lint_passed, Some(true), "{report}");
        assert!(report.contains("test: pass"), "{report}");
        assert!(report.contains("lint: pass"), "{report}");
        assert!(report.contains("build: pass"), "{report}");
        let all_tasks =
            w.wf.task_inbox(json!({"workflow_id": wid, "state": "all"}))
                .unwrap();
        assert_eq!(
            all_tasks["tasks"].as_array().unwrap().len(),
            0,
            "dial 85 must run tests, lint, and build without opening any cards: {all_tasks}"
        );
    }

    // 2. Dial 84 with no sandbox: first verify_gate opens 3 computer-only cards (one each for
    //    test, lint, build); second verify_gate in the same run runs all three with 0 new cards.
    //    A deny rule on `test.run.unsandboxed_modified` then refuses even at dial 85.
    {
        let w = world().await;
        assert!(w.hub.confining_sandbox().is_none());
        w.wf.governance_dial_set(json!({"value": 84}), "desktop")
            .unwrap();
        let base = w.executor("acme/gridcalc#84");
        let mut row = base.workflow.clone().unwrap();
        for (key, value) in all_three_params.as_object().unwrap() {
            row.params[key] = value.clone();
        }
        let wid = row.workflow_id.clone();
        let tmp = tempfile::tempdir().unwrap();
        let wt = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::write(
            wt.join("package.json"),
            r#"{"scripts":{"test":"true test","lint":"true lint","build":"true build"}}"#,
        )
        .unwrap();
        let exec = DaemonExecutor::new(
            Some(w.hub.clone()),
            Some(wt.clone()),
            Arc::downgrade(&w.wf),
            Some(row),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        exec.worktree.set(wt).unwrap();

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = stop.clone();
        let wf_bg = w.wf.clone();
        let wid_bg = wid.clone();
        let responder = std::thread::spawn(move || {
            let mut answered = 0usize;
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(inbox) =
                    wf_bg.task_inbox(json!({"workflow_id": wid_bg, "state": "pending"}))
                {
                    if let Some(tasks) = inbox["tasks"].as_array() {
                        for t in tasks {
                            if t["subject"]["computer_only"] == true
                                && t["subject"]["unconfined_check"] == true
                            {
                                if let (Some(tid), Some(rev)) =
                                    (t["task_id"].as_str(), t["revision"].as_i64())
                                {
                                    let _ = wf_bg.task_respond(
                                        json!({
                                            "task_id": tid,
                                            "expected_revision": rev,
                                            "command_id": format!("acc-84-{tid}"),
                                            "response": "accept",
                                            "wait": false,
                                        }),
                                        "local:test",
                                    );
                                    answered += 1;
                                }
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            answered
        });

        let directive = make_directive();
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-verify-84",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let call = ExactCall::VerifyGate {
            gate_id: "verify".into(),
            required_checks: vec!["test".into(), "lint".into(), "build".into()],
            checks: vec![],
        };
        let outcome1 = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let answered = responder.join().unwrap();

        let report1 = outcome1
            .artifacts
            .first()
            .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
            .unwrap_or_default();
        assert_eq!(outcome1.status, CallStatus::Succeeded, "{report1}");
        assert!(report1.contains("test: pass"), "{report1}");
        assert!(report1.contains("lint: pass"), "{report1}");
        assert!(report1.contains("build: pass"), "{report1}");
        assert_eq!(
            answered, 3,
            "dial 84 must ask once each for test, lint, and build"
        );

        // Second verify_gate in the SAME run with NO responder: reuses the 3 approvals!
        let outcome2 = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
        let report2 = outcome2
            .artifacts
            .first()
            .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
            .unwrap_or_default();
        assert_eq!(outcome2.status, CallStatus::Succeeded, "{report2}");
        let all_tasks =
            w.wf.task_inbox(json!({"workflow_id": wid, "state": "all", "limit": 50}))
                .unwrap();
        assert_eq!(
            all_tasks["tasks"].as_array().unwrap().len(),
            3,
            "second verify_gate in the same run must not open any new cards: {all_tasks}"
        );

        // Deny rule on `shell.run.local` beats prior approval AND dial 85.
        w.wf.governance_dial_set(json!({"value": 85}), "desktop")
            .unwrap();
        w.wf.block_action_for_tests("shell.run.local");
        let outcome_denied = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
        assert_eq!(
            (outcome_denied.status, outcome_denied.note.as_deref()),
            (CallStatus::Blocked, Some("governance.denied")),
            "deny rule must beat prior approval and dial 85"
        );
    }
}
