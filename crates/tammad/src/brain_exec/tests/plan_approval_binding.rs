//! Component tests for plan-showing approvals and SHA-256 plan-hash binding in
//! [`DaemonExecutor`]:
//! - `wait_plan_evidence` attaches the full untruncated local plan output (never truncated even
//!   above 10,000 chars), redacts secrets via `PendingHuman::with_plan_evidence`, isolates across
//!   `run_id`s, and skips non-approval waits unless `binds` is explicit.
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
                orchestrator: false,
                approves: false,
            },
            WaitOption {
                id: "reject".into(),
                label: "Reject".into(),
                orchestrator: false,
                approves: false,
            },
        ],
        action_key: action_key.map(str::to_owned),
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        binds: binds.map(|s| tamma_brain_client::protocol::WaitBinds::Legacy(s.to_owned())),
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: None,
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
    let wait = make_wait(HumanWaitKind::PlanDecision, "plan", None, Some("plan"));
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

    // Plain Question wait without binds does not attach unrelated plan text.
    let q_wait = make_wait(HumanWaitKind::Question, "clarify", None, None);
    assert!(exec.wait_plan_evidence("run-a", &q_wait).is_none());

    // An explicit bind attaches even on an Escalation wait.
    let esc_wait = make_wait(HumanWaitKind::Escalation, "verify", None, Some("plan"));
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
    let run_tracker_with = |run_id: &str, params: Option<serde_json::Value>| {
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
                        params,
                    },
                )
            })
        })
    };
    let run_tracker = |run_id: &str| run_tracker_with(run_id, None);

    let plan_v1 = "## Plan v1\nLabel issue with tamma:p2.";
    wf.keep_cloud_output(&wf_row, "run-bind-1", "planner", "plan", 1, plan_v1)
        .unwrap();
    let wait = make_wait(
        HumanWaitKind::ActionApproval,
        "bookkeep",
        Some("effect:git.issue.labels.set"),
        Some("plan"),
    );
    let ev = exec
        .wait_plan_evidence("run-bind-1", &wait)
        .expect("plan v1 evidence");
    let binding = ApprovedWaitBinding {
        action_key: wait.action_key.clone(),
        binds: wait.binds.as_ref().map(|b| b.name().to_owned()),
        plan_stage_id: Some(ev.stage_id.clone()),
        plan_sha256: Some(ev.sha256.clone()),
        plan_truncated: ev.truncated,
        plan_invalid: ev.invalid,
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
            plan_stage_id: Some(ev_huge.stage_id),
            plan_sha256: Some(ev_huge.sha256),
            plan_truncated: true,
            plan_invalid: false,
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
            plan_stage_id: None,
            plan_sha256: None,
            plan_truncated: false,
            plan_invalid: false,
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
    //    a missing bound stage, tampered implicit evidence, or parameterized
    //    tracker calls following any of those MUST force a real human approval card instead of
    //    silently automating.
    wf.governance_dial_set(serde_json::json!({"value": 100}), "test")
        .unwrap();

    // 4a. Changed bound plan at dial 100 forces human re-approval (both with and without params).
    wf.keep_cloud_output(&wf_row, "run-dial100", "planner", "plan", 1, "## Plan A")
        .unwrap();
    let ev_a = exec
        .wait_plan_evidence("run-dial100", &wait)
        .expect("plan A evidence");
    let bind_a = ApprovedWaitBinding {
        action_key: Some("effect:git.issue.labels.set".into()),
        binds: Some("plan".into()),
        plan_stage_id: Some(ev_a.stage_id),
        plan_sha256: Some(ev_a.sha256),
        plan_truncated: false,
        plan_invalid: false,
    };
    exec.on_wait_approved("run-dial100", &bind_a);
    wf.keep_cloud_output(&wf_row, "run-dial100", "planner", "plan", 2, "## Plan B")
        .unwrap();
    let (changed_100, changed_100_gated) = run_tracker("run-dial100");
    assert!(
        changed_100_gated,
        "changed bound plan must force human approval even at dial 100"
    );
    assert_eq!(changed_100.note.as_deref(), Some("tracker_action.denied"));
    assert_eq!(changed_100.action_outcome, Some(ActionOutcome::Denied));

    // Parameterized call after changed bound plan ALSO forces human approval at dial 100.
    exec.on_wait_approved("run-dial100", &bind_a);
    let (changed_params_100, changed_params_gated) =
        run_tracker_with("run-dial100", Some(serde_json::json!({"label": "p1"})));
    assert!(
        changed_params_gated,
        "parameterized tracker_action must not bypass forced human approval on changed plan"
    );
    assert_eq!(
        changed_params_100.note.as_deref(),
        Some("tracker_action.denied")
    );
    assert_eq!(
        changed_params_100.action_outcome,
        Some(ActionOutcome::Denied)
    );

    // 4b. An explicit bind whose stage is missing must NOT record
    //     an unbound grant and must force human approval even at dial 100 (including with params).
    let missing_ev_binding = ApprovedWaitBinding {
        action_key: Some("effect:git.issue.labels.set".into()),
        binds: Some("missing_stage".into()),
        plan_stage_id: None,
        plan_sha256: None,
        plan_truncated: false,
        plan_invalid: false,
    };
    exec.on_wait_approved("run-dial100", &missing_ev_binding);
    let (missing_ev_100, missing_ev_100_gated) = run_tracker("run-dial100");
    assert!(
        missing_ev_100_gated,
        "a missing bound stage must force human approval even at dial 100"
    );
    assert_eq!(
        missing_ev_100.note.as_deref(),
        Some("tracker_action.denied")
    );
    assert_eq!(missing_ev_100.action_outcome, Some(ActionOutcome::Denied));

    exec.on_wait_approved("run-dial100", &missing_ev_binding);
    let (missing_ev_params, missing_ev_params_gated) =
        run_tracker_with("run-dial100", Some(serde_json::json!({"label": "p1"})));
    assert!(
        missing_ev_params_gated,
        "parameterized tracker_action must not bypass RequireHuman at dial 100"
    );
    assert_eq!(
        missing_ev_params.note.as_deref(),
        Some("tracker_action.denied")
    );
    assert_eq!(
        missing_ev_params.action_outcome,
        Some(ActionOutcome::Denied)
    );

    // 4c. Implicit fallback wait (`binds: None`) where the persisted
    //     step output has a mismatched sha256 marks `invalid: true` -> `PendingHuman.plan_invalid`
    //     -> `RequireHuman` (never downgrading to `Unbound`), forcing human approval at dial 100.
    let corrupted_wait = make_wait(
        HumanWaitKind::ActionApproval,
        "bookkeep",
        Some("effect:git.issue.labels.set"),
        None,
    );
    wf.keep_cloud_output(
        &wf_row,
        "run-tampered",
        "planner",
        "plan",
        1,
        "## Original plan text",
    )
    .unwrap();
    {
        let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
        let raw: String = conn
            .query_row(
                "SELECT response FROM receipts WHERE scope = 'inputs.kept.cloud.steps' AND command_id = ?1",
                rusqlite::params![&wf_row.workflow_id],
                |r| r.get(0),
            )
            .unwrap();
        let tampered = raw.replace("## Original plan text", "## Tampered plan text");
        assert_ne!(tampered, raw);
        conn.execute(
            "UPDATE receipts SET response = ?1 WHERE scope = 'inputs.kept.cloud.steps' AND command_id = ?2",
            rusqlite::params![tampered, &wf_row.workflow_id],
        )
        .unwrap();
    }
    let bad_ev = exec
        .wait_plan_evidence("run-tampered", &corrupted_wait)
        .expect("corrupted step must return invalid evidence, not None");
    assert!(bad_ev.invalid);
    let pending_bad = PendingHuman::from_directive("run-tampered", corrupted_wait.clone())
        .with_plan_evidence(Some(bad_ev));
    assert!(pending_bad.plan_body.is_none());
    assert!(pending_bad.plan_invalid);
    exec.on_wait_approved(
        "run-tampered",
        &ApprovedWaitBinding {
            action_key: pending_bad.action_key.clone(),
            binds: pending_bad.binds.clone(),
            plan_stage_id: pending_bad.plan_stage_id.clone(),
            plan_sha256: pending_bad.plan_sha256.clone(),
            plan_truncated: pending_bad.plan_truncated,
            plan_invalid: pending_bad.plan_invalid,
        },
    );
    let (tampered_100, tampered_100_gated) = run_tracker("run-tampered");
    assert!(
        tampered_100_gated,
        "implicit evidence digest mismatch must never downgrade to an unbound grant"
    );
    assert_eq!(tampered_100.note.as_deref(), Some("tracker_action.denied"));
    assert_eq!(tampered_100.action_outcome, Some(ActionOutcome::Denied));

    // 4d. Blank tampered text with a stale persisted sha256 also returns `invalid: true`
    //     rather than `None`, so it never downgrades to `Unbound` even with both selectors absent.
    wf.keep_cloud_output(
        &wf_row,
        "run-tampered-blank",
        "planner",
        "plan",
        1,
        "## Original plan before blanking",
    )
    .unwrap();
    {
        let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
        let raw: String = conn
            .query_row(
                "SELECT response FROM receipts WHERE scope = 'inputs.kept.cloud.steps' AND command_id = ?1",
                rusqlite::params![&wf_row.workflow_id],
                |r| r.get(0),
            )
            .unwrap();
        let blanked = raw.replace("## Original plan before blanking", "   ");
        assert_ne!(blanked, raw);
        conn.execute(
            "UPDATE receipts SET response = ?1 WHERE scope = 'inputs.kept.cloud.steps' AND command_id = ?2",
            rusqlite::params![blanked, &wf_row.workflow_id],
        )
        .unwrap();
    }
    let blank_bad_ev = exec
        .wait_plan_evidence("run-tampered-blank", &corrupted_wait)
        .expect("blank tampered text must return invalid evidence, not None");
    assert!(blank_bad_ev.invalid);
    let pending_blank_bad =
        PendingHuman::from_directive("run-tampered-blank", corrupted_wait.clone())
            .with_plan_evidence(Some(blank_bad_ev));
    assert!(pending_blank_bad.plan_body.is_none());
    assert!(pending_blank_bad.plan_invalid);
    exec.on_wait_approved(
        "run-tampered-blank",
        &ApprovedWaitBinding {
            action_key: pending_blank_bad.action_key.clone(),
            binds: pending_blank_bad.binds.clone(),
            plan_stage_id: pending_blank_bad.plan_stage_id.clone(),
            plan_sha256: pending_blank_bad.plan_sha256.clone(),
            plan_truncated: pending_blank_bad.plan_truncated,
            plan_invalid: pending_blank_bad.plan_invalid,
        },
    );
    let (blank_tampered_100, blank_tampered_gated) = run_tracker("run-tampered-blank");
    assert!(
        blank_tampered_gated,
        "blank tampered implicit evidence must never downgrade to an unbound grant"
    );
    assert_eq!(
        blank_tampered_100.note.as_deref(),
        Some("tracker_action.denied")
    );
    assert_eq!(
        blank_tampered_100.action_outcome,
        Some(ActionOutcome::Denied)
    );
}

/// An approval that was open while Tamma updated names the plan's own hash. It still can be given
/// for that plan, and for no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_from_before_the_hash_key_is_of_its_own_plan_only() {
    let w = world().await;
    let exec = w.executor("#50");
    let wf_row = exec.workflow.as_ref().expect("workflow row").clone();
    let plan = "the plan as it was shown";
    let own = tamma_workflows::requirements::stages::sha256_hex(plan.as_bytes());
    let mut wait = make_wait(HumanWaitKind::PlanDecision, "confirm", None, None);
    wait.binds = Some(tamma_brain_client::protocol::WaitBinds::Structured {
        name: "draft".into(),
        sha256: own.clone(),
    });
    let evidence_of = |text: &str| {
        w.wf.keep_cloud_output(&wf_row, "run-old-bind", "planner", "draft", 1, text)
            .unwrap();
        exec.wait_plan_evidence("run-old-bind", &wait)
            .expect("evidence")
    };

    let unchanged = evidence_of(plan);
    assert!(!unchanged.invalid);
    assert_eq!((unchanged.body.as_str(), unchanged.sha256), (plan, own));

    let changed = evidence_of("another plan");
    assert!(changed.invalid && changed.body.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn structured_binds_verifies_cell_sha256_and_for_each_targets_reads_untruncated_stage() {
    let w = world().await;
    let exec = w.executor("#49");
    let wf = exec.workflows.upgrade().expect("workflows");
    let wf_row = exec.workflow.as_ref().expect("workflow row").clone();

    let draft_text = r#"{"targets": ["svc-alpha", "svc-beta"]}"#;
    let draft_sha = tamma_workflows::requirements::stages::sha256_hex(draft_text.as_bytes());
    wf.keep_cloud_output(
        &wf_row,
        "run-struct-bind",
        "planner",
        "draft",
        1,
        draft_text,
    )
    .unwrap();

    // 1. Structured `binds: {name, sha256}` matching live untruncated SHA-256 succeeds.
    let mut matching_wait = make_wait(HumanWaitKind::PlanDecision, "confirm", None, None);
    matching_wait.binds = Some(tamma_brain_client::protocol::WaitBinds::Structured {
        name: "draft".into(),
        sha256: wf
            .sent_hash(&wf_row.workflow_id, "run-struct-bind", &draft_sha)
            .unwrap(),
    });
    let ev_ok = exec
        .wait_plan_evidence("run-struct-bind", &matching_wait)
        .expect("matching structured binds must return evidence");
    assert!(!ev_ok.invalid);
    assert_eq!(ev_ok.sha256, draft_sha);

    // 2. Structured `binds: {name, sha256}` with mismatched SHA-256 fails closed (`invalid: true`).
    let mut mismatched_wait = matching_wait.clone();
    mismatched_wait.binds = Some(tamma_brain_client::protocol::WaitBinds::Structured {
        name: "draft".into(),
        sha256: "f".repeat(64),
    });
    let ev_bad = exec
        .wait_plan_evidence("run-struct-bind", &mismatched_wait)
        .expect("mismatched structured binds must return invalid evidence");
    assert!(ev_bad.invalid, "mismatched binds.sha256 must fail closed");

    // 3. `for_each_targets` reads untruncated local stage output, and fails closed on missing/truncated.
    assert_eq!(
        exec.for_each_targets("run-struct-bind", "draft"),
        tamma_brain_client::ForEachTargetSource::Targets(vec![
            "svc-alpha".into(),
            "svc-beta".into()
        ])
    );
    assert_eq!(
        exec.for_each_targets("run-struct-bind", "missing_stage"),
        tamma_brain_client::ForEachTargetSource::Missing
    );
    let oversized = format!(r#"{{"targets": ["{}"]}}"#, "x".repeat(70_000));
    wf.keep_cloud_output(&wf_row, "run-struct-bind", "planner", "huge", 2, &oversized)
        .unwrap();
    assert_eq!(
        exec.for_each_targets("run-struct-bind", "huge"),
        tamma_brain_client::ForEachTargetSource::Truncated
    );

    // 4. `preflight_for_each_calls` rejects target-unaware mutating calls (git_action,
    //    tracker_action, verify_gate) before running target-0, while allowing provider_turn.
    let dir = lone_step("apply");
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-struct-bind",
        depth: 0,
        directive: &dir,
        cancel: &cancel,
    };
    assert_eq!(
        exec.preflight_for_each_calls(
            &ctx,
            &[ExactCall::ProviderTurn {
                role: tamma_brain_client::protocol::Role::Implementer,
                tier: tamma_brain_client::protocol::ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                timeout_ms: None,
                skill: None,
            }]
        ),
        None
    );
    assert_eq!(
        exec.preflight_for_each_calls(
            &ctx,
            &[
                ExactCall::ProviderTurn {
                    role: tamma_brain_client::protocol::Role::Implementer,
                    tier: tamma_brain_client::protocol::ModelTier::Balanced,
                    allowed_tools: vec!["read".into()],
                    max_turns: Some(2),
                    timeout_ms: None,
                    skill: None,
                },
                ExactCall::GitAction {
                    action_key: "commit".into(),
                    base_ref: None,
                    allow_detached: None,
                },
            ]
        ),
        Some("failed"),
        "target-unaware git_action must fail preflight before target-0 executes"
    );
    assert_eq!(
        exec.preflight_for_each_calls(
            &ctx,
            &[ExactCall::TrackerAction {
                action: "close_issue".into(),
                params: None,
            }]
        ),
        Some("failed")
    );
}
