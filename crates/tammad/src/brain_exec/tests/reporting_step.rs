//! What a step is comes from its flow, not from its role's name (#1181): a `reviewer` step that
//! declares its own report is a report, not a review. It needs no verdict, and it neither gives
//! nor clears the run's approval. Every step the flow declares as a review still needs its
//! verdict, and a `reviewer` step that declares nothing is a review, as before.

use super::triage_run::{reply, world, World};
use super::{DaemonExecutor, TurnPermissions};
use serde_json::{json, Value};
use tamma_brain_client::driver::{CallOutcome, CallStatus, ExactCallExecutor, StepContext};
use tamma_brain_client::mock::CatalogStage;
use tamma_brain_client::protocol::{ExactCall, ModelTier, Role, StepDirective};
use tokio_util::sync::CancellationToken;

const VERDICT_PROMPT: &str = "- \"verdict\": \"approve\", \"request_changes\", or \"reject\"";

fn read_only_step(stage: &str, role: Role, output: Option<Value>) -> StepDirective {
    StepDirective {
        step_id: format!("step-{stage}"),
        step_seq: 3,
        stage_id: stage.into(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("## {stage}\nLook at the made-up change."),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        }],
        max_retries: 0,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-reporting-step".into(),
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
        output,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        accepts_action_outcomes: Vec::new(),
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    }
}

/// A `reviewer` step whose flow declares a report of its own.
fn reporting_step() -> StepDirective {
    read_only_step(
        "look_over",
        Role::Reviewer,
        Some(json!({
            "report": {"fit": {"enum": ["fits", "strays"]}},
            "result_from": "fit",
        })),
    )
}

/// Runs `step`'s turn, answered with `body`. Returns the outcome and the prompt it was sent.
fn run(
    w: &World,
    exec: &DaemonExecutor,
    step: &StepDirective,
    body: &str,
) -> (CallOutcome, String) {
    let body = body.to_owned();
    w.account.next_turn_from(move |_| reply(body));
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-reporting-step",
        depth: 0,
        directive: step,
        cancel: &cancel,
    };
    let out = tokio::task::block_in_place(|| exec.execute(&ctx, &step.exact_calls[0]));
    let prompt = w
        .account
        .requests()
        .last()
        .expect("a turn ran")
        .input
        .clone();
    (out, prompt)
}

fn set_delivery(exec: &DaemonExecutor, approved: bool) {
    let mut d = exec.delivery.lock().unwrap();
    d.verified = true;
    d.approved = approved;
}

fn delivery(exec: &DaemonExecutor) -> (bool, bool) {
    let d = exec.delivery.lock().unwrap();
    (d.verified, d.approved)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reporting_reviewer_step_needs_no_verdict_and_leaves_an_approval_standing() {
    let w = world().await;
    let exec = w.executor("#1181");
    set_delivery(&exec, true);
    exec.delivery.lock().unwrap().check_output =
        zeroize::Zeroizing::new("CHECKS-SAY 12 passed".into());

    // Neither a plain report nor one that reads like a refusal touches the approval.
    for body in [
        json!({"fit": "strays"}),
        json!({"fit": "fits", "verdict": "request_changes",
               "issues": [{"id": "x", "severity": "blocking", "description": "made up"}]}),
    ] {
        let (out, prompt) = run(&w, &exec, &reporting_step(), &body.to_string());
        assert_eq!(out.status, CallStatus::Succeeded, "{out:?}");
        assert_eq!(out.note, None);
        assert_eq!(out.review_approved, None, "a report is not a vote");
        assert_eq!(delivery(&exec), (true, true), "{body}");
        assert!(!prompt.contains(VERDICT_PROMPT), "{prompt}");
        // Its role still decides what it is shown.
        assert!(prompt.contains("CHECKS-SAY 12 passed"), "{prompt}");
    }
    // It wrote no part of the change, so its account may still review it.
    let d = exec.delivery.lock().unwrap();
    assert!(d.authors.is_empty());
    assert!(d.author_vendors.is_empty());
    assert!(!d.unknown_author_vendor);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reporting_step_never_creates_an_approval_whatever_it_says() {
    let w = world().await;
    let exec = w.executor("#1181");
    exec.delivery.lock().unwrap().refused = true;
    // A flow may even name its own report field like a review's.
    let own_verdict = read_only_step(
        "sum_up",
        Role::Reviewer,
        Some(json!({
            "report": {"verdict": {"enum": ["approve", "request_changes", "comment"]}},
            "result_from": "verdict",
        })),
    );
    for (step, body) in [
        (reporting_step(), "approved".to_owned()),
        (
            reporting_step(),
            json!({"fit": "fits", "verdict": "approve", "approved": true, "issues": []})
                .to_string(),
        ),
        (own_verdict, json!({"verdict": "approve"}).to_string()),
    ] {
        set_delivery(&exec, false);
        let (out, _) = run(&w, &exec, &step, &body);
        assert_eq!(out.status, CallStatus::Succeeded, "{body}: {out:?}");
        assert_eq!(out.review_approved, None, "{body}");
        assert_eq!(delivery(&exec), (true, false), "{body}");
        assert!(exec.delivery.lock().unwrap().refused, "{body}");
    }
}

/// The rule is the declaration's, so it holds for a reporting step of any role. A step that
/// may write starts a new change and clears the approval, report or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_from_another_role_keeps_the_approval_unless_the_step_may_write() {
    let w = world().await;
    let exec = w.executor("#1181");
    let report = json!({"report": {"fit": {"enum": ["fits", "strays"]}}});
    let body = json!({"fit": "fits"}).to_string();

    set_delivery(&exec, true);
    let reads = read_only_step("look_over", Role::Tester, Some(report.clone()));
    let (out, _) = run(&w, &exec, &reads, &body);
    assert_eq!(out.status, CallStatus::Succeeded, "{out:?}");
    assert_eq!(delivery(&exec), (true, true));

    let writes = read_only_step("change_it", Role::Developer, Some(report));
    let (out, _) = run(&w, &exec, &writes, &body);
    assert_eq!(out.status, CallStatus::Succeeded, "{out:?}");
    assert_eq!(delivery(&exec), (false, false));

    // A step of another role that declares nothing clears it, as before.
    set_delivery(&exec, true);
    let silent = read_only_step("look_over", Role::Tester, None);
    let (out, _) = run(&w, &exec, &silent, &body);
    assert_eq!(out.status, CallStatus::Succeeded, "{out:?}");
    assert_eq!(delivery(&exec), (true, false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_declared_review_and_a_silent_reviewer_step_still_need_their_verdict() {
    let w = world().await;
    let exec = w.executor("#1181");
    let report = json!({"report": {"fit": {"enum": ["fits", "strays"]}}});
    let progress = json!({"report": {"round": {"enum": ["approved", "progress", "stuck"]}}});
    let step = |vote: Option<bool>, schema: Option<&str>, output: Option<Value>| {
        let mut d = read_only_step("judge", Role::Reviewer, output);
        d.review_vote = vote;
        d.output_schema = schema.map(str::to_owned);
        d
    };
    // (step, its receipt is a vote)
    for (d, vote) in [
        (step(Some(true), None, None), true),
        (step(None, Some("review_vote"), None), true),
        // Declared as a review: a report beside it changes nothing.
        (step(Some(true), None, Some(report.clone())), true),
        (step(None, Some("review_findings"), Some(report)), false),
        (step(None, None, Some(progress)), false),
        // Declares nothing about its answer: a review, as before.
        (step(None, None, None), false),
        (
            step(
                None,
                None,
                Some(json!({"local": {"text": {"max_chars": 10}}})),
            ),
            false,
        ),
    ] {
        let shown = format!("{:?} {:?} {:?}", d.review_vote, d.output_schema, d.output);
        set_delivery(&exec, true);
        let (out, prompt) = run(&w, &exec, &d, r#"{"fit": "fits"}"#);
        let missing = if vote {
            CallStatus::NeedsRevision
        } else {
            CallStatus::Blocked
        };
        assert_eq!(out.status, missing, "{shown}: {out:?}");
        assert_eq!(
            out.note.as_deref(),
            Some("review.missing_verdict"),
            "{shown}"
        );
        assert!(prompt.contains(VERDICT_PROMPT), "{shown}");
        assert_eq!(delivery(&exec), (true, false), "{shown}");

        let (out, _) = run(&w, &exec, &d, r#"{"verdict": "approve", "issues": []}"#);
        assert_eq!(out.status, CallStatus::Succeeded, "{shown}: {out:?}");
        assert_eq!(out.review_approved, Some(true), "{shown}");
        assert_eq!(delivery(&exec), (true, true), "{shown}");
    }
}

/// Flow files let other roles vote on a change too. Their vote gives and takes the approval as a
/// reviewer's does, also a `developer`'s, whose other turns start a new change and clear it; and
/// the change after it, or the next vote, gets their review.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vote_of_any_role_is_the_review_and_starts_no_change() {
    for role in [Role::Pentester, Role::Developer, Role::Tester] {
        let w = world().await;
        let exec = w.executor("#1181");
        let mut vote = read_only_step("judge", role, None);
        vote.review_vote = Some(true);
        for (body, approved) in [
            (json!({"verdict": "approve", "issues": []}), true),
            (
                json!({"verdict": "request_changes", "issues": [
                    {"id": "x1", "severity": "blocking", "description": "OPEN-ISSUE"}]}),
                false,
            ),
        ] {
            set_delivery(&exec, !approved);
            let (out, prompt) = run(&w, &exec, &vote, &body.to_string());
            assert_eq!(out.status, CallStatus::Succeeded, "{role:?}: {out:?}");
            assert_eq!(out.review_approved, Some(approved), "{role:?}");
            assert!(prompt.contains(VERDICT_PROMPT), "{role:?}: {prompt}");
            // Still verified: the vote changed nothing.
            assert_eq!(delivery(&exec), (true, approved), "{role:?}");
            assert!(exec.delivery.lock().unwrap().authors.is_empty(), "{role:?}");
        }

        let (_, prompt) = run(&w, &exec, &vote, r#"{"verdict": "comment"}"#);
        assert!(
            prompt.contains("Your previous review"),
            "{role:?}: {prompt}"
        );
        assert!(prompt.contains("OPEN-ISSUE"), "{role:?}: {prompt}");
        let next = read_only_step("next", Role::Implementer, None);
        let (_, prompt) = run(&w, &exec, &next, "done");
        assert!(prompt.contains("OPEN-ISSUE"), "{role:?}: {prompt}");
    }
}

/// What a turn saves says whether its step was a review, and a later change or a re-review gets the
/// review, never the newer report. The same in a child run, which starts with a copy of the report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_change_and_a_re_review_get_the_review_and_not_a_newer_report() {
    for copied_to_a_child_run in [false, true] {
        let w = world().await;
        let exec = w.executor("#1181");
        let mut review = read_only_step("judge", Role::Reviewer, None);
        review.step_seq = 1;
        let body = json!({"verdict": "request_changes", "issues": [
            {"id": "x1", "severity": "blocking", "description": "OPEN-ISSUE"}]});
        run(&w, &exec, &review, &body.to_string());
        let mut report = reporting_step();
        report.step_seq = 2;
        let (out, _) = run(
            &w,
            &exec,
            &report,
            r#"{"fit": "fits", "note": "REPORT-ONLY"}"#,
        );
        assert_eq!(out.status, CallStatus::Succeeded, "{out:?}");

        if copied_to_a_child_run {
            // The copy is the newest output now.
            exec.prepare_child_inputs(
                "run-reporting-step",
                "run-child",
                &["look_over".to_owned()],
                &Default::default(),
            );
            let id = &exec.workflow.as_ref().unwrap().workflow_id;
            let copy =
                w.wf.cloud_step_output_by_stage(id, "run-child", "look_over")
                    .unwrap()
                    .expect("the child run has its copy");
            assert!(copy.text.contains("REPORT-ONLY"));
            assert_eq!(copy.review, Some(false));
        }

        for role in [Role::Implementer, Role::Reviewer] {
            let (_, prompt) = run(&w, &exec, &read_only_step("next", role, None), "done");
            assert!(prompt.contains("OPEN-ISSUE"), "{role:?}: {prompt}");
            assert!(!prompt.contains("REPORT-ONLY"), "{role:?}: {prompt}");
        }
    }
}

/// The approval asks for what the step does. The action it is judged by does not change.
#[test]
fn a_reporting_step_does_not_ask_to_review() {
    let asked = |d: &StepDirective| {
        let p = TurnPermissions::for_turn(d, d.role, &["read".to_owned()]).unwrap();
        p.actions
            .into_iter()
            .find(|(action, _)| *action == "agent-action:review-diff")
            .expect("the review action")
            .1
    };
    assert_eq!(
        asked(&reporting_step()),
        "Read the project changes and report on them?"
    );
    let mut review = reporting_step();
    review.review_vote = Some(true);
    for d in [review, read_only_step("judge", Role::Reviewer, None)] {
        assert_eq!(asked(&d), "Review the project changes?");
    }
}

/// Through the driver and the mock cell: the receipt carries the declared report and result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reporting_reviewer_step_finishes_with_its_declared_result() {
    let w = world().await;
    let flow = "made-up-report-only";
    w.mock
        .set_catalog_flow(flow, vec![CatalogStage::Step(Box::new(reporting_step()))]);
    w.account
        .next_turn_from(|_| reply(json!({"fit": "strays"}).to_string()));
    let params = serde_json::from_value(json!({
        "workflow_id": flow,
        "issue": {"title": "Made-up report"},
        "wait": true,
    }))
    .unwrap();
    let done = w
        .svc
        .run_from_chat(params, w.executor("acme/ledger#1181"))
        .await
        .unwrap();
    assert_eq!(done["status"], "completed", "{done}");
    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 1, "{receipts:?}");
    assert_eq!(receipts[0]["status"], "succeeded");
    assert_eq!(receipts[0]["report"], json!({"fit": "strays"}));
    assert_eq!(receipts[0]["result"], "strays");
    assert!(receipts[0]
        .get("review_approved")
        .is_none_or(Value::is_null));
    assert_eq!(w.account.requests().len(), 1, "no repair turn");
}
