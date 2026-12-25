//! End-to-end component tests for Q-D3 catalog review progress (`approved`, `progress`, `stuck`)
//! through [`DaemonExecutor::execute`].

use super::triage_run::{reply, world};
use serde_json::json;
use tamma_brain_client::driver::{CallStatus, ExactCallExecutor, StepContext};
use tamma_brain_client::protocol::{ExactCall, ModelTier, ReportValue, Role, StepDirective};
use tokio_util::sync::CancellationToken;

fn review_directive(step_seq: u32, with_progress_output: bool) -> StepDirective {
    StepDirective {
        step_id: format!("step-review-{step_seq}"),
        step_seq,
        stage_id: "review".into(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role: Role::Reviewer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: "## review\nReview the made-up fix.".into(),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role: Role::Reviewer,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        }],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-review-progress".into(),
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
        output: with_progress_output.then(|| {
            json!({
                "report": {
                    "progress": {
                        "enum": ["approved", "progress", "stuck"]
                    }
                }
            })
        }),
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        accepts_action_outcomes: Vec::new(),
        prompt: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_review_reports_progress_stuck_and_approved_across_rounds() {
    let w = world().await;
    let exec = w.executor("#88");
    let cancel = CancellationToken::new();

    let run_round = |seq: u32, body: serde_json::Value, with_output: bool| {
        w.account.next_turn_from(move |_| reply(body.to_string()));
        let d = review_directive(seq, with_output);
        let ctx = StepContext {
            run_id: "run-qd3-1",
            depth: 0,
            directive: &d,
            cancel: &cancel,
        };
        let call = d.exact_calls[0].clone();
        exec.execute(&ctx, &call)
    };

    // Round 1: initial blocking finding `f1` -> `progress`.
    let r1 = run_round(
        1,
        json!({
            "verdict": "request_changes",
            "review_issues": [{"id": "f1", "severity": "major", "category": "bug"}]
        }),
        true,
    );
    assert_eq!(r1.status, CallStatus::NeedsRevision);
    assert_eq!(r1.result.as_deref(), Some("progress"));
    assert_eq!(
        r1.report.get("progress"),
        Some(&ReportValue::Text("progress".into()))
    );

    // Round 2: `f1` resolved, new finding `f2` -> `progress`.
    let r2 = run_round(
        2,
        json!({
            "verdict": "request_changes",
            "review_issues": [{"id": "f2", "severity": "major", "category": "bug"}]
        }),
        true,
    );
    assert_eq!(r2.result.as_deref(), Some("progress"));
    assert_eq!(
        r2.report.get("progress"),
        Some(&ReportValue::Text("progress".into()))
    );

    // Round 3: `f1` comes back (strike 1 -> try different -> still `progress`).
    let r3 = run_round(
        3,
        json!({
            "verdict": "request_changes",
            "review_issues": [{"id": "f1", "severity": "major", "category": "bug"}]
        }),
        true,
    );
    assert_eq!(r3.result.as_deref(), Some("progress"));
    assert_eq!(
        r3.report.get("progress"),
        Some(&ReportValue::Text("progress".into()))
    );

    // Round 4: `f1` repeats again (strike 2 -> `stuck`!).
    let r4 = run_round(
        4,
        json!({
            "verdict": "request_changes",
            "review_issues": [{"id": "f1", "severity": "major", "category": "bug"}]
        }),
        true,
    );
    assert_eq!(r4.result.as_deref(), Some("stuck"));
    assert_eq!(
        r4.report.get("progress"),
        Some(&ReportValue::Text("stuck".into()))
    );

    // Round 5: reviewer approves -> `approved`!
    let r5 = run_round(5, json!({"verdict": "approve", "review_issues": []}), true);
    assert_eq!(r5.status, CallStatus::Succeeded);
    assert_eq!(r5.result.as_deref(), Some("approved"));
    assert_eq!(
        r5.report.get("progress"),
        Some(&ReportValue::Text("approved".into()))
    );

    // Legacy directive without `output` leaves `report`, `result`, and persisted review history untouched.
    let legacy = run_round(6, json!({"verdict": "approve", "review_issues": []}), false);
    assert_eq!(legacy.status, CallStatus::Succeeded);
    assert!(legacy.result.is_none());
    assert!(legacy.report.is_empty());

    // Stale `done_checks` from an earlier delivery attempt and stale unverified `checked_tree`
    // must NEVER trigger false `TESTS_REGRESSED` or `NO_CHANGE` strikes once the current
    // revision is unverified/repaired.
    {
        let mut del = exec.delivery.lock().unwrap();
        del.done_checks = Some(zeroize::Zeroizing::new("old delivery check failure".into()));
        del.checked_tree = Some("stale-tree-oid".into());
        del.verified = false;
        del.last_verify_passed = Some(true);
    }
    let run_fresh = |seq: u32, finding: &str| {
        let body = json!({
            "verdict": "request_changes",
            "review_issues": [{"id": finding, "severity": "major", "category": "bug"}]
        });
        w.account.next_turn_from(move |_| reply(body.to_string()));
        let d = review_directive(seq, true);
        let ctx = StepContext {
            run_id: "run-qd3-stale-guard",
            depth: 0,
            directive: &d,
            cancel: &cancel,
        };
        exec.execute(&ctx, &d.exact_calls[0])
    };
    assert_eq!(run_fresh(1, "issue_a").result.as_deref(), Some("progress"));
    assert_eq!(run_fresh(2, "issue_b").result.as_deref(), Some("progress"));
    assert_eq!(run_fresh(3, "issue_c").result.as_deref(), Some("progress"));

    // An early-exit `verify_gate` (e.g., empty check list / governance refusal) must clear any
    // prior `last_verify_passed = Some(false)` and `checked_tree` so subsequent review rounds do
    // not accumulate false `TESTS_REGRESSED` strikes from a previous revision's failure.
    {
        let mut del = exec.delivery.lock().unwrap();
        del.last_verify_passed = Some(false);
        del.checked_tree = Some("stale-tree-oid".into());
        del.verified = false;
    }
    let gate_dir = review_directive(10, false);
    let gate_ctx = StepContext {
        run_id: "run-qd3-stale-guard",
        depth: 0,
        directive: &gate_dir,
        cancel: &cancel,
    };
    let gate_out = exec.execute(
        &gate_ctx,
        &ExactCall::VerifyGate {
            gate_id: "g1".into(),
            required_checks: Vec::new(),
            checks: Vec::new(),
        },
    );
    assert_eq!(gate_out.status, CallStatus::Blocked);
    {
        let del = exec.delivery.lock().unwrap();
        assert_eq!(del.last_verify_passed, None);
        assert_eq!(del.checked_tree, None);
    }
    assert_eq!(run_fresh(4, "issue_d").result.as_deref(), Some("progress"));
    assert_eq!(run_fresh(5, "issue_e").result.as_deref(), Some("progress"));
}
