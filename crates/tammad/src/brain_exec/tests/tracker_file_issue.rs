//! Engine 12 daemon tests for `tracker_action` key `file_issue` and user-cancelled workflow
//! finalization (`finish_cloud_workflow_run(..., "cancelled")`).

use super::*;
use serde_json::json;
use tamma_brain_client::driver::{build_receipt, CallStatus, ExactCallExecutor, StepContext};
use tamma_brain_client::protocol::{
    ActionOutcome, ExactCall, ModelTier, ReceiptStatus, Role, StepDirective,
};
use tamma_workflows::issues::RecordingIssues;
use tokio_util::sync::CancellationToken;

fn step(stage_id: &str) -> StepDirective {
    StepDirective {
        step_id: "step-file-issue".into(),
        step_seq: 1,
        stage_id: stage_id.into(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role: Role::Orchestrator,
        recommended_tier: ModelTier::Fast,
        compiled_brief: "File follow-up issue in project tracker.".into(),
        acceptance_checks: Vec::new(),
        exact_calls: Vec::new(),
        max_retries: 0,
        directive_hash: "e".repeat(64),
        expires_at_ms: u64::MAX,
        watermark_id: "wm-e12".into(),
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
        prompt: None,
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        accepts_action_outcomes: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tracker_action_file_issue_validates_files_reuses_and_honors_governance() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    cfg.workflows.requirements.gate_work = false;
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();

    let wf =
        Arc::new(Workflows::open(cfg.workflows, super::shell_approvals::gate_events()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value": 100}), "desktop")
        .unwrap();
    let issues = RecordingIssues::new();
    wf.set_issue_tracker(issues.clone());

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj-e12",
                "brief": "Engine 12 tracker file_issue test",
                "dry_run": true,
                "wait": false
            }),
            "desktop",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let row = WorkflowRow {
        workflow_id: wf_id.clone(),
        definition_id: "adl.issue-to-pr".into(),
        definition_version: 1,
        project_id: "proj-e12".into(),
        issue_id: String::new(),
        correlation_id: wf_id.clone(),
        status: "running".into(),
        generation: started["generation"].as_i64().unwrap(),
        dry_run: true,
        graph: Vec::new(),
        stage_index: 0,
        params: json!({"brief": "Engine 12 tracker file_issue test"}),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: tamma_core::now_rfc3339(),
        updated_at: tamma_core::now_rfc3339(),
    };

    let exec = DaemonExecutor::new(None, None, Arc::downgrade(&wf), Some(row), pids.clone());
    let cancel = CancellationToken::new();
    let d = step("file_follow_up");
    let ctx = StepContext {
        run_id: "run-e12-1",
        depth: 0,
        directive: &d,
        cancel: &cancel,
    };

    // 1. Valid `file_issue` without labels files a real issue and returns `Done` + `FiledIssue`.
    let o1 = exec.execute(
        &ctx,
        &ExactCall::TrackerAction {
            action: "file_issue".into(),
            params: Some(json!({
                "title": "Follow up on parser edge case",
                "body": "Handle empty payload cleanly without panicking."
            })),
        },
    );
    assert_eq!(o1.status, CallStatus::Succeeded);
    assert_eq!(o1.action_outcome, Some(ActionOutcome::Done));
    let filed1 = o1.filed_issue.clone().expect("filed_issue");
    assert!(filed1.is_valid());
    assert!(!filed1.reused);
    let r1 = build_receipt(vec![o1]);
    assert_eq!(r1.status, ReceiptStatus::Succeeded);
    assert_eq!(r1.filed_issue, Some(filed1));

    // 2. Valid `file_issue` with allowed labels (`tech-debt`, `tamma:p2`) files and then reuses.
    let call_labeled = ExactCall::TrackerAction {
        action: "file_issue".into(),
        params: Some(json!({
            "title": "Clean up legacy cache",
            "body": "See src/cache.rs for details.",
            "labels": ["tech-debt", "tamma:p2"]
        })),
    };
    let o2 = exec.execute(&ctx, &call_labeled);
    assert_eq!(o2.status, CallStatus::Succeeded);
    assert_eq!(o2.action_outcome, Some(ActionOutcome::Done));
    let filed2 = o2.filed_issue.expect("filed_issue with labels");
    assert!(!filed2.reused);

    let o2_again = exec.execute(&ctx, &call_labeled);
    assert_eq!(o2_again.status, CallStatus::Succeeded);
    assert_eq!(o2_again.action_outcome, Some(ActionOutcome::Done));
    let filed2_reused = o2_again.filed_issue.expect("reused filed_issue");
    assert!(filed2_reused.reused);
    assert_eq!(filed2_reused.number, filed2.number);

    // 3. Invalid params fail closed with `file_issue.invalid_call` and file zero extra issues.
    let count_before = issues.creates().len();
    for bad_params in [
        None,
        Some(json!({"title": "Missing body"})),
        Some(json!({"body": "Missing title"})),
        Some(json!({"title": "   ", "body": "Blank title"})),
        Some(json!({"title": "Blank body", "body": "   "})),
        Some(json!({"title": "x".repeat(201), "body": "Title too long"})),
        Some(
            json!({"title": format!(" {} ", "x".repeat(199)), "body": "201 raw chars with spaces"}),
        ),
        Some(json!({"title": "\tLeading tab", "body": "Control char in raw title"})),
        Some(json!({"title": "Trailing newline\n", "body": "Newline in raw title"})),
        Some(json!({"title": "Body too long", "body": "y".repeat(4_001)})),
        Some(json!({"title": "Null labels", "body": "Explicit null labels", "labels": null})),
        Some(json!({"title": "Bad label", "body": "Body", "labels": ["urgent"]})),
        Some(json!({"title": "Dup label", "body": "Body", "labels": ["tech-debt", "tech-debt"]})),
        Some(json!({"title": "Extra key", "body": "Body", "extra": true})),
    ] {
        let bad = exec.execute(
            &ctx,
            &ExactCall::TrackerAction {
                action: "file_issue".into(),
                params: bad_params,
            },
        );
        assert_eq!(bad.status, CallStatus::Failed);
        assert_eq!(bad.note.as_deref(), Some("file_issue.invalid_call"));
        assert!(bad.filed_issue.is_none());
    }
    assert_eq!(issues.creates().len(), count_before);

    // 4. Missing workflow store reports `unsupported` (never `Done`).
    let detached = DaemonExecutor::new(None, None, Weak::new(), None, pids);
    let unsup = detached.execute(
        &ctx,
        &ExactCall::TrackerAction {
            action: "file_issue".into(),
            params: Some(json!({
                "title": "Detached issue",
                "body": "Should report unsupported without a workflow store."
            })),
        },
    );
    assert_eq!(unsup.status, CallStatus::Blocked);
    assert_eq!(unsup.note.as_deref(), Some("tracker_action.denied"));
    // Note: without a workflow store, `self.allowed` denies closed with `tracker_action.denied`.
    assert_eq!(unsup.action_outcome, Some(ActionOutcome::Denied));

    // 5. `finish_cloud_workflow_run` with `"cancelled"` marks the workflow `cancelled` (NOT `failed`).
    wf.finish_cloud_workflow_run(&wf_id, "sample-flow", "run-e12-1", "cancelled")
        .unwrap();
    let status_json = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(status_json["status"], "cancelled");
}
