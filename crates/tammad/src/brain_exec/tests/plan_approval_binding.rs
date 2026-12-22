//! Component tests for plan-showing approvals and SHA-256 plan-hash binding in
//! [`DaemonExecutor`]:
//! - `wait_plan_evidence` attaches the full untruncated local plan output (never truncated even
//!   above 10,000 chars), redacts secrets via `PendingHuman::with_plan_evidence`, isolates across
//!   `run_id`s, and skips non-approval waits unless `binds` or `evidence_stage_id` is explicit.
//! - `on_wait_approved` + `tracker_action` bind single-use action grants to the exact SHA-256 of
//!   the plan shown at approval time: unchanged plan honors ONE execution, a changed plan or
//!   truncated/missing bound plan fails closed and re-asks.

use super::triage_run::world;
use super::*;
use tamma_brain_client::driver::{
    ApprovedWaitBinding, CallStatus, ExactCallExecutor, PendingHuman, StepContext,
};
use tamma_brain_client::protocol::{
    ActionOutcome, AwaitHumanDirective, ExactCall, HumanWaitKind, WaitOption,
};
use tokio_util::sync::CancellationToken;

fn make_wait(
    kind: HumanWaitKind,
    stage_id: &str,
    action_key: Option<&str>,
    binds: Option<&str>,
    evidence_stage_id: Option<&str>,
) -> AwaitHumanDirective {
    AwaitHumanDirective {
        wait_id: "wait-plan-1".into(),
        step_seq: 4,
        stage_id: stage_id.into(),
        kind,
        reason_code: Some("plan.confirm".into()),
        question: "Approve this plan?".into(),
        options: vec![
            WaitOption {
                id: "approve".into(),
                label: "Approve".into(),
            },
            WaitOption {
                id: "reject".into(),
                label: "Reject".into(),
            },
        ],
        action_key: action_key.map(str::to_owned),
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        binds: binds.map(str::to_owned),
        evidence_stage_id: evidence_stage_id.map(str::to_owned),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_plan_evidence_shows_full_plan_redacts_secrets_and_isolates_runs() {
    let w = world().await;
    let exec = w.executor("#101");
    let wf = exec.workflows.upgrade().expect("workflows");
    let wf_row = exec.workflow.as_ref().expect("workflow row").clone();

    let token_prefix = ["gh", "p_"].concat();
    let synthetic_token = format!("{token_prefix}{}", "z9Y8x7W6v5U4".repeat(3));
    let long_plan = format!(
        "## Execution Plan\n1. Update config\nSecret: {synthetic_token}\n{}TAIL_MARKER_8812",
        "step description line\n".repeat(550)
    );
    assert!(long_plan.len() > 11_000);
    wf.keep_cloud_output(&wf_row, "run-a", "planner", "plan", 1, &long_plan)
        .unwrap();

    // PlanDecision in run-a gets the full untruncated plan + exact sha256.
    let wait = make_wait(
        HumanWaitKind::PlanDecision,
        "plan",
        None,
        Some("plan"),
        None,
    );
    let ev = exec
        .wait_plan_evidence("run-a", &wait)
        .expect("plan evidence attached for run-a");
    assert_eq!(ev.stage_id, "plan");
    assert!(!ev.truncated);
    assert_eq!(
        ev.sha256,
        tamma_brain_client::device::sha256_hex(long_plan.as_bytes())
    );
    let pending = PendingHuman::from_directive("run-a", wait.clone()).with_plan_evidence(Some(ev));
    let shown = pending.plan_body.as_deref().expect("plan_body present");
    assert!(shown.contains("TAIL_MARKER_8812"), "must not truncate");
    assert!(
        !shown.contains(&synthetic_token),
        "known token must be redacted before display"
    );

    // Run-id isolation: run-b never sees run-a's plan.
    assert!(exec.wait_plan_evidence("run-b", &wait).is_none());

    // Plain Question wait without binds/evidence_stage_id does not attach unrelated plan text.
    let q_wait = make_wait(HumanWaitKind::Question, "clarify", None, None, None);
    assert!(exec.wait_plan_evidence("run-a", &q_wait).is_none());

    // Explicit evidence_stage_id attaches even on an Escalation wait.
    let esc_wait = make_wait(
        HumanWaitKind::Escalation,
        "verify",
        None,
        None,
        Some("plan"),
    );
    assert!(exec.wait_plan_evidence("run-a", &esc_wait).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_hash_binding_grants_once_when_unchanged_and_reasks_when_plan_changes() {
    let w = world().await;
    let exec = w.executor("#102");
    let wf = exec.workflows.upgrade().expect("workflows");
    wf.governance_dial_set(serde_json::json!({"value": 0}), "test")
        .unwrap();
    let wf_row = exec.workflow.as_ref().expect("workflow row").clone();
    let directive = lone_step("bookkeep");
    let run_tracker = |run_id: &str| {
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id,
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        tokio::task::block_in_place(|| {
            super::shell_approvals::watching_gates(&wf_row.workflow_id, &cancel, || {
                exec.execute(
                    &ctx,
                    &ExactCall::TrackerAction {
                        action: "tracker.issue.label".into(),
                        params: None,
                    },
                )
            })
        })
    };

    let plan_v1 = "## Plan v1\nLabel issue with tamma:p2.";
    wf.keep_cloud_output(&wf_row, "run-bind-1", "planner", "plan", 1, plan_v1)
        .unwrap();
    let wait = make_wait(
        HumanWaitKind::ActionApproval,
        "bookkeep",
        Some("effect:git.issue.labels.set"),
        Some("plan"),
        None,
    );
    let ev = exec
        .wait_plan_evidence("run-bind-1", &wait)
        .expect("plan v1 evidence");
    let binding = ApprovedWaitBinding {
        action_key: wait.action_key.clone(),
        binds: wait.binds.clone(),
        evidence_stage_id: wait.evidence_stage_id.clone(),
        plan_stage_id: Some(ev.stage_id.clone()),
        plan_sha256: Some(ev.sha256.clone()),
        plan_truncated: ev.truncated,
    };

    // 1. Approve v1 and execute while plan is unchanged -> single-use grant succeeds without
    //    opening a second approval card (hits closed `tracker_action.unsupported`).
    exec.on_wait_approved("run-bind-1", &binding);
    assert!(exec.verify_approved_plan_hash("run-bind-1", "plan"));
    let (first, first_gated) = run_tracker("run-bind-1");
    assert!(
        !first_gated,
        "unchanged bound plan must not re-open an approval card"
    );
    assert_eq!(first.status, CallStatus::Blocked);
    assert_eq!(first.note.as_deref(), Some("tracker_action.unsupported"));
    assert_eq!(first.action_outcome, None);

    // Second execution consumes no extra grant -> re-opens an approval card and returns denied.
    let (second, second_gated) = run_tracker("run-bind-1");
    assert!(second_gated, "second call must re-ask");
    assert_eq!(second.note.as_deref(), Some("tracker_action.denied"));
    assert_eq!(second.action_outcome, Some(ActionOutcome::Denied));

    // 2. Approve v1 again, then mutate the plan to v2 BEFORE execution -> hash mismatch!
    //    Both `verify_approved_plan_hash` and `tracker_action` fail closed and re-ask.
    exec.on_wait_approved("run-bind-1", &binding);
    let plan_v2 = "## Plan v2\nDifferent target and labels!";
    wf.keep_cloud_output(&wf_row, "run-bind-1", "planner", "plan", 2, plan_v2)
        .unwrap();
    assert!(!exec.verify_approved_plan_hash("run-bind-1", "plan"));
    let (changed, changed_gated) = run_tracker("run-bind-1");
    assert!(changed_gated, "changed plan must re-open an approval card");
    assert_eq!(changed.status, CallStatus::Blocked);
    assert_eq!(changed.note.as_deref(), Some("tracker_action.denied"));
    assert_eq!(changed.action_outcome, Some(ActionOutcome::Denied));

    // 3. Truncated plan or missing bound plan fails closed at `on_wait_approved` and re-asks.
    let huge = "P".repeat(tamma_workflows::cloud_inputs::MAX_TEXT + 256);
    wf.keep_cloud_output(&wf_row, "run-bind-2", "planner", "plan", 1, &huge)
        .unwrap();
    let ev_huge = exec
        .wait_plan_evidence("run-bind-2", &wait)
        .expect("truncated plan evidence");
    assert!(ev_huge.truncated);
    exec.on_wait_approved(
        "run-bind-2",
        &ApprovedWaitBinding {
            action_key: Some("effect:git.issue.labels.set".into()),
            binds: Some("plan".into()),
            evidence_stage_id: None,
            plan_stage_id: Some(ev_huge.stage_id),
            plan_sha256: Some(ev_huge.sha256),
            plan_truncated: true,
        },
    );
    assert!(!exec.verify_approved_plan_hash("run-bind-2", "plan"));
    let (denied_trunc, trunc_gated) = run_tracker("run-bind-2");
    assert!(trunc_gated, "truncated plan must never pre-authorize");
    assert_eq!(denied_trunc.note.as_deref(), Some("tracker_action.denied"));
    assert_eq!(denied_trunc.action_outcome, Some(ActionOutcome::Denied));

    // Missing bound stage (`binds: Some("missing")`, `plan_sha256: None`) -> fails closed.
    exec.on_wait_approved(
        "run-bind-2",
        &ApprovedWaitBinding {
            action_key: Some("effect:git.issue.labels.set".into()),
            binds: Some("missing".into()),
            evidence_stage_id: None,
            plan_stage_id: None,
            plan_sha256: None,
            plan_truncated: false,
        },
    );
    let (denied_missing, missing_gated) = run_tracker("run-bind-2");
    assert!(
        missing_gated,
        "missing bound stage must never pre-authorize"
    );
    assert_eq!(
        denied_missing.note.as_deref(),
        Some("tracker_action.denied")
    );
    assert_eq!(denied_missing.action_outcome, Some(ActionOutcome::Denied));

    // 4. Even at governance dial 100 (fully automated), a changed bound plan, a truncated plan,
    //    or a missing explicit `evidence_stage_id` (even without `binds`) MUST force a real
    //    human approval card instead of silently automating.
    wf.governance_dial_set(serde_json::json!({"value": 100}), "test")
        .unwrap();

    // 4a. Changed bound plan at dial 100 forces human re-approval.
    wf.keep_cloud_output(&wf_row, "run-dial100", "planner", "plan", 1, "## Plan A")
        .unwrap();
    let ev_a = exec
        .wait_plan_evidence("run-dial100", &wait)
        .expect("plan A evidence");
    exec.on_wait_approved(
        "run-dial100",
        &ApprovedWaitBinding {
            action_key: Some("effect:git.issue.labels.set".into()),
            binds: Some("plan".into()),
            evidence_stage_id: None,
            plan_stage_id: Some(ev_a.stage_id),
            plan_sha256: Some(ev_a.sha256),
            plan_truncated: false,
        },
    );
    wf.keep_cloud_output(&wf_row, "run-dial100", "planner", "plan", 2, "## Plan B")
        .unwrap();
    let (changed_100, changed_100_gated) = run_tracker("run-dial100");
    assert!(
        changed_100_gated,
        "changed bound plan must force human approval even at dial 100"
    );
    assert_eq!(changed_100.note.as_deref(), Some("tracker_action.denied"));
    assert_eq!(changed_100.action_outcome, Some(ActionOutcome::Denied));

    // 4b. Explicit `evidence_stage_id` with `binds: None` and missing evidence must NOT record
    //     an unbound grant and must force human approval even at dial 100.
    exec.on_wait_approved(
        "run-dial100",
        &ApprovedWaitBinding {
            action_key: Some("effect:git.issue.labels.set".into()),
            binds: None,
            evidence_stage_id: Some("missing_stage".into()),
            plan_stage_id: None,
            plan_sha256: None,
            plan_truncated: false,
        },
    );
    let (missing_ev_100, missing_ev_100_gated) = run_tracker("run-dial100");
    assert!(
        missing_ev_100_gated,
        "missing explicit evidence_stage_id must force human approval even at dial 100"
    );
    assert_eq!(
        missing_ev_100.note.as_deref(),
        Some("tracker_action.denied")
    );
    assert_eq!(missing_ev_100.action_outcome, Some(ActionOutcome::Denied));
}
