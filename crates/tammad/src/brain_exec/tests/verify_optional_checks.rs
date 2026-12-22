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
    let w = world().await;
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
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
    let report = outcome
        .artifacts
        .first()
        .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
        .unwrap_or_default();
    let verified = exec.delivery.lock().unwrap().verified;
    (outcome, verified, report)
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
