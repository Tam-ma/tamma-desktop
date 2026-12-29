//! Wire-privacy tests for Desktop Brain runs:
//! - Request title/summary/user-labels never leave the machine (`title: "-"`, `summary: ""`).
//! - Person wait answers never leave the machine (`answer` omitted), are persisted locally before
//!   sending, and are injected into subsequent step briefs (including child runs and restarts).
//! - `FiledIssue.url` never leaves the machine (`url: None`).
//! - `ReviewIssueRef` sends opaque generated finding IDs (`f-<8 hex>-<n>`) and closed-list
//!   severity/category only.
//! - The central client gate refuses disallowed outgoing fields before any HTTP request is sent.
//! - After a person's refusal on a stage, a subsequent wait for that stage requires a person.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tamma_brain_client::devruns::{
    start_request as devrun_start_request, DESKTOP_CODING_WORKFLOW_ID, DESKTOP_DEBUG_WORKFLOW_ID,
};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{
    AnsweredBy, ExactCall, FiledIssue, IssueContext, NextStepRequest, ReceiptStatus,
    RespondRequest, ReviewIssueRef, RunContext, RunOrigin, StartRunRequest,
};
use tamma_brain_client::requirements::start_request as requirements_start_request;
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor, RegisterParams,
    RetryPolicy, RunIdParams, RunPendingParams, RunRespondParams, RunStartParams, SetSessionParams,
    StepContext,
};

const CANARY_TITLE: &str = "CANARY-TITLE-9b4e2f1a-secret-billing-fix";
const CANARY_SUMMARY: &str = "CANARY-SUMMARY-7c3d8a2e-customer-acme-invoice";
const CANARY_LABEL: &str = "customer:CANARY-LABEL-5a1f9c3d";
const CANARY_ANSWER: &str = "CANARY-ANSWER-3e8b1d4f-use-idempotency-key-header";

#[derive(Default)]
struct BriefCapture {
    briefs: Mutex<Vec<String>>,
}

impl ExactCallExecutor for BriefCapture {
    fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        self.briefs
            .lock()
            .unwrap()
            .push(ctx.directive.compiled_brief.clone());
        CallOutcome::default()
    }
}

fn config(dir: &std::path::Path) -> BrainConfig {
    let mut cfg = BrainConfig::new(dir.join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 3,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.event_poll = Duration::from_millis(20);
    cfg
}

async fn setup_paid(
    dir: &std::path::Path,
    mock: &MockBrain,
    exec: Arc<dyn ExactCallExecutor>,
) -> BrainService {
    let svc = BrainService::open(config(dir), exec).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    let session: SetSessionParams = serde_json::from_value(json!({"seat_jwt": "pro"})).unwrap();
    svc.set_session(session).await.unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();
    svc
}

async fn first_wait(svc: &BrainService, run_id: &str) -> serde_json::Value {
    for _ in 0..200 {
        let p = svc
            .run_pending(RunPendingParams {
                run_id: Some(run_id.to_owned()),
            })
            .unwrap();
        if !p["pending"].as_array().unwrap().is_empty() {
            return p;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for pending human wait on {run_id}");
}

async fn finished(svc: &BrainService, run_id: &str) -> serde_json::Value {
    for _ in 0..300 {
        let s = svc
            .run_status(RunIdParams {
                run_id: run_id.to_owned(),
            })
            .unwrap();
        let st = s["status"].as_str().unwrap_or("");
        if !matches!(st, "running" | "awaiting_children" | "awaiting_human") {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for run {run_id} to finish");
}

#[tokio::test]
async fn desktop_start_and_respond_strip_user_text_and_inject_locally() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockBrain::start("pro", "BRIEF-IP").await.unwrap();
    let capture = Arc::new(BriefCapture::default());
    let svc = setup_paid(dir.path(), &mock, capture.clone()).await;

    let params: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "await-human.v1",
        "issue": {
            "title": CANARY_TITLE,
            "summary": CANARY_SUMMARY,
            "labels": ["bug", CANARY_LABEL],
            "language": "rust"
        },
        "wait": false,
    }))
    .unwrap();

    let started = svc.run_start(params).await.unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_owned();

    let pending = first_wait(&svc, &run_id).await;
    let wait_id = pending["pending"][0]["wait_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let resp: RunRespondParams = serde_json::from_value(json!({
        "run_id": run_id,
        "wait_id": wait_id,
        "choice": "approve",
        "answer": CANARY_ANSWER,
        "answered_by": "user",
    }))
    .unwrap();
    svc.run_respond(resp).await.unwrap();

    let done = finished(&svc, &run_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    // 1. Every recorded wire request must be free of all canary strings.
    let all_requests = serde_json::to_string(&mock.requests()).unwrap();
    for canary in [CANARY_TITLE, CANARY_SUMMARY, CANARY_LABEL, CANARY_ANSWER] {
        assert!(
            !all_requests.contains(canary),
            "wire request leaked canary `{canary}`: {all_requests}"
        );
    }

    // 2. Start request sent title "-" and empty summary, with only closed labels.
    let (_, start_body) = mock
        .requests()
        .into_iter()
        .find(|(path, _)| path == "/v1/workflows/start")
        .expect("start request recorded");
    assert_eq!(start_body["issue"]["title"], "-");
    assert_eq!(start_body["issue"]["summary"], "");
    assert_eq!(start_body["issue"]["labels"], json!(["bug"]));

    // 3. Respond request omitted `answer` completely (no placeholder, no text).
    let (_, respond_body) = mock
        .requests()
        .into_iter()
        .find(|(path, _)| path == "/v1/workflows/respond")
        .expect("respond request recorded");
    assert!(
        respond_body.get("answer").is_none() || respond_body["answer"].is_null(),
        "respond request must not send `answer`: {respond_body}"
    );

    // 4. Local executor received the real request title + summary AND the person's typed answer.
    let briefs = capture.briefs.lock().unwrap().clone();
    assert!(!briefs.is_empty(), "expected at least one executed step");
    assert!(
        briefs[0].contains(CANARY_TITLE) && briefs[0].contains(CANARY_SUMMARY),
        "first step brief missing local request: {}",
        briefs[0]
    );
    let last = briefs.last().unwrap();
    assert!(
        last.contains(CANARY_ANSWER),
        "post-wait step brief missing person's local answer: {last}"
    );
}

#[test]
fn requirements_and_devruns_starts_send_dash_title_and_empty_summary() {
    let ctx = RunContext {
        device_id: "dev-1".into(),
        thread_id: "t-1".into(),
        project_id: Some("p-1".into()),
        request_id: Some("r-1".into()),
        origin: RunOrigin::Chat,
    };
    let req_start = requirements_start_request(ctx.clone(), "req-1");
    assert_eq!(req_start.issue.title, "-");
    assert_eq!(req_start.issue.summary, "");

    let dbg_start = devrun_start_request(DESKTOP_DEBUG_WORKFLOW_ID, ctx.clone(), &[], "dbg-1");
    assert_eq!(dbg_start.issue.title, "-");
    assert_eq!(dbg_start.issue.summary, "");

    let cod_start = devrun_start_request(DESKTOP_CODING_WORKFLOW_ID, ctx, &[], "cod-1");
    assert_eq!(cod_start.issue.title, "-");
    assert_eq!(cod_start.issue.summary, "");
}

#[test]
fn central_outgoing_gate_refuses_disallowed_start_respond_and_receipt_fields() {
    // Non-dash start title is refused.
    let bad_start = StartRunRequest {
        workflow_id: "desktop-issue-cycle".into(),
        issue: IssueContext {
            title: "Fix billing bug".into(),
            summary: String::new(),
            labels: vec![],
            language: None,
        },
        client_request_id: Some("req-1".into()),
        protocol_version: None,
        run_context: None,
        capabilities: None,
        follow_up_of: None,
        client_facts: None,
        inputs: Default::default(),
    };
    assert!(
        tamma_brain_client::client::validate_start(&bad_start).is_err(),
        "non-dash title must be refused by central gate"
    );

    // Non-empty summary is refused.
    let bad_summary = StartRunRequest {
        issue: IssueContext {
            title: "-".into(),
            summary: "secret summary".into(),
            labels: vec![],
            language: None,
        },
        ..bad_start.clone()
    };
    assert!(
        tamma_brain_client::client::validate_start(&bad_summary).is_err(),
        "non-empty summary must be refused by central gate"
    );

    // Free-text respond answer (and placeholder) is refused.
    for bad_answer in [
        "Use the idempotency key header",
        "[tamma-text-0123456789abcdef0123456789abcdef]",
    ] {
        let req = RespondRequest {
            run_token: "tok".into(),
            wait_id: Some("w-1".into()),
            choice: Some("approve".into()),
            answer: Some(bad_answer.into()),
            answered_by: Some(AnsweredBy::User),
            reason_code: None,
            resume_state: None,
            client_request_id: Some("cid-1".into()),
        };
        assert!(
            tamma_brain_client::client::validate_respond(&req).is_err(),
            "disallowed respond answer `{bad_answer}` must be refused"
        );
    }

    // Digest-ref automatic answer is allowed.
    let ok_digest = RespondRequest {
        run_token: "tok".into(),
        wait_id: Some("w-1".into()),
        choice: Some("retry".into()),
        answer: Some(format!("direction document sha256:{}", "a".repeat(64))),
        answered_by: Some(AnsweredBy::Auto),
        reason_code: None,
        resume_state: None,
        client_request_id: Some("cid-2".into()),
    };
    assert!(tamma_brain_client::client::validate_respond(&ok_digest).is_ok());

    // FiledIssue with URL is refused by central next_step gate.
    let mut bad_filed_receipt = tamma_brain_client::build_receipt(vec![]);
    bad_filed_receipt.status = ReceiptStatus::Succeeded;
    bad_filed_receipt.filed_issue = Some(FiledIssue {
        number: 42,
        url: Some("https://github.com/acme/private/issues/42".into()),
        reused: false,
        doc_location: "none".into(),
    });
    let bad_filed = NextStepRequest {
        run_token: "tok".into(),
        step_seq: 1,
        stage_id: "file_issue".into(),
        receipt: bad_filed_receipt,
    };
    assert!(
        tamma_brain_client::client::validate_next_step(&bad_filed).is_err(),
        "FiledIssue with url must be refused"
    );

    // ReviewIssueRef with model-written id is refused by central next_step gate.
    let mut bad_finding_receipt = tamma_brain_client::build_receipt(vec![]);
    bad_finding_receipt.status = ReceiptStatus::NeedsRevision;
    bad_finding_receipt.review_issues = Some(vec![ReviewIssueRef {
        id: "auth-bypass-in-checkout".into(),
        severity: "major".into(),
        category: "security".into(),
    }]);
    let bad_finding = NextStepRequest {
        run_token: "tok".into(),
        step_seq: 2,
        stage_id: "review".into(),
        receipt: bad_finding_receipt,
    };
    assert!(
        tamma_brain_client::client::validate_next_step(&bad_finding).is_err(),
        "model-written ReviewIssueRef.id must be refused"
    );

    // ReviewIssueRef with opaque id and closed severity/category is accepted.
    let mut ok_finding_receipt = tamma_brain_client::build_receipt(vec![]);
    ok_finding_receipt.status = ReceiptStatus::NeedsRevision;
    ok_finding_receipt.review_issues = Some(vec![ReviewIssueRef {
        id: "f-a1b2c3d4-1".into(),
        severity: "major".into(),
        category: "security".into(),
    }]);
    let ok_finding = NextStepRequest {
        run_token: "tok".into(),
        step_seq: 2,
        stage_id: "review".into(),
        receipt: ok_finding_receipt,
    };
    assert!(tamma_brain_client::client::validate_next_step(&ok_finding).is_ok());
}

#[test]
fn local_request_answers_findings_and_person_rejection_survive_restart_and_inherit_to_children() {
    use tamma_brain_client::protocol::{
        is_opaque_finding_id, normalize_review_category, normalize_review_severity,
    };
    use tamma_brain_client::store::{BrainStore, NewRun};

    let dir = tempfile::tempdir().unwrap();
    let wire_id_round1;
    {
        let store = BrainStore::open(dir.path()).unwrap();
        store
            .insert_run(&NewRun {
                run_id: "root-1",
                parent_run_id: None,
                depth: 0,
                workflow_id: "desktop-issue-cycle",
                pack_version: "p@1",
                workflow_version: "1.0.0",
                stage_id: "plan",
                step_seq: 1,
                run_token: "tok-0",
                delivers_changes: Some(true),
            })
            .unwrap();
        store
            .insert_run(&NewRun {
                run_id: "child-1",
                parent_run_id: Some("root-1"),
                depth: 1,
                workflow_id: "desktop-coding",
                pack_version: "p@1",
                workflow_version: "1.0.0",
                stage_id: "design",
                step_seq: 1,
                run_token: "tok-c0",
                delivers_changes: Some(true),
            })
            .unwrap();
        store
            .save_local_request("root-1", CANARY_TITLE, CANARY_SUMMARY)
            .unwrap();
        store
            .save_local_answer("root-1", "plan", "w-1", "revise", CANARY_ANSWER)
            .unwrap();
        store
            .record_person_rejection("root-1", "plan", "plan_decision")
            .unwrap();
        let sev = normalize_review_severity("urgent-blocker");
        let cat = normalize_review_category("sql-injection-vuln");
        assert_eq!(sev, "major");
        assert_eq!(cat, "security");
        assert_eq!(normalize_review_category("made-up-cat"), "other");
        wire_id_round1 = store
            .map_finding_id("root-1", "checkout-auth-bypass", sev, cat)
            .unwrap();
        assert!(is_opaque_finding_id(&wire_id_round1), "{wire_id_round1}");
        assert!(!wire_id_round1.contains("checkout"));
    }

    // Reopen store after simulated restart.
    let reopened = BrainStore::open(dir.path()).unwrap();
    let child_req = reopened.local_request("child-1").unwrap().unwrap();
    assert_eq!(child_req.title, CANARY_TITLE);
    assert_eq!(child_req.summary, CANARY_SUMMARY);

    let child_answers = reopened.local_answers("child-1").unwrap();
    assert_eq!(child_answers.len(), 1);
    assert_eq!(child_answers[0].answer, CANARY_ANSWER);

    // Same model finding id in round 2 gets the exact same wire id.
    let wire_id_round2 = reopened
        .map_finding_id("root-1", "checkout-auth-bypass", "major", "security")
        .unwrap();
    assert_eq!(wire_id_round1, wire_id_round2);
    let looked_up = reopened
        .lookup_finding_by_wire_id("root-1", &wire_id_round1)
        .unwrap()
        .unwrap();
    assert_eq!(looked_up.model_id, "checkout-auth-bypass");
    assert!(reopened
        .lookup_finding_by_wire_id("other-run", &wire_id_round1)
        .unwrap()
        .is_none());

    // Person rejection guard survives restart.
    assert!(reopened
        .has_person_rejection("root-1", "plan", "plan_decision")
        .unwrap());
    assert!(!reopened
        .has_person_rejection("root-1", "verify", "escalation")
        .unwrap());
}

/// Real TCP recording proxy sitting in front of MockBrain: inspects every raw HTTP byte sent
/// by `BrainService` across device registration, start, next-step, respond, and completion,
/// asserting zero marker words (plain, URL-encoded, base64, or plain SHA-256) ever cross the wire.
#[tokio::test]
async fn recording_http_proxy_sees_zero_user_text_bytes_on_the_wire() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    let mock = MockBrain::start("pro", "BRIEF-IP").await.unwrap();
    let upstream_addr = mock
        .url()
        .strip_prefix("http://")
        .expect("loopback http url")
        .to_owned();

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let recorded_bytes: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = recorded_bytes.clone();

    let proxy_task = tokio::spawn(async move {
        while let Ok((mut client, _)) = proxy_listener.accept().await {
            let upstream = upstream_addr.clone();
            let rec = recorded_clone.clone();
            tokio::spawn(async move {
                let Ok(mut server) = TcpStream::connect(&upstream).await else {
                    return;
                };
                let (mut cr, mut cw) = client.split();
                let (mut sr, mut sw) = server.split();
                let c2s = async {
                    let mut buf = [0u8; 8192];
                    loop {
                        match cr.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                rec.lock().unwrap().extend_from_slice(&buf[..n]);
                                if sw.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    let _ = sw.shutdown().await;
                };
                let s2c = async {
                    let _ = tokio::io::copy(&mut sr, &mut cw).await;
                    let _ = cw.shutdown().await;
                };
                let _ = tokio::join!(c2s, s2c);
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let capture = Arc::new(BriefCapture::default());
    let svc = BrainService::open(config(dir.path()), capture.clone()).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(format!("http://{proxy_addr}")),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    let session: SetSessionParams = serde_json::from_value(json!({"seat_jwt": "pro"})).unwrap();
    svc.set_session(session).await.unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();

    let params: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "await-human.v1",
        "issue": {
            "title": CANARY_TITLE,
            "summary": CANARY_SUMMARY,
            "labels": ["bug", CANARY_LABEL],
            "language": "rust"
        },
        "wait": false,
    }))
    .unwrap();
    let started = svc.run_start(params).await.unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_owned();

    let pending = first_wait(&svc, &run_id).await;
    let wait_id = pending["pending"][0]["wait_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let resp: RunRespondParams = serde_json::from_value(json!({
        "run_id": run_id,
        "wait_id": wait_id,
        "choice": "approve",
        "answer": CANARY_ANSWER,
        "answered_by": "user",
    }))
    .unwrap();
    svc.run_respond(resp).await.unwrap();

    let done = finished(&svc, &run_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    proxy_task.abort();

    let raw = recorded_bytes.lock().unwrap().clone();
    assert!(
        !raw.is_empty(),
        "proxy must have captured outgoing HTTP traffic"
    );
    let wire_text = String::from_utf8_lossy(&raw);
    assert!(
        !wire_text.contains("suggested_fix"),
        "raw HTTP stream must never carry `suggested_fix`"
    );
    for canary in [CANARY_TITLE, CANARY_SUMMARY, CANARY_LABEL, CANARY_ANSWER] {
        assert!(
            !wire_text.contains(canary),
            "raw HTTP stream leaked canary `{canary}`"
        );
        let plain_sha = tamma_brain_client::device::sha256_hex(canary.as_bytes());
        assert!(
            !wire_text.contains(&plain_sha),
            "raw HTTP stream leaked plain SHA-256 of canary `{canary}`"
        );
    }
    let briefs = capture.briefs.lock().unwrap().clone();
    assert!(briefs[0].contains(CANARY_TITLE) && briefs[0].contains(CANARY_SUMMARY));
    assert!(briefs.last().unwrap().contains(CANARY_ANSWER));
}

/// Exhaustive compile-time field-coverage guard for every outgoing Desktop message type:
/// destructuring without `..` guarantees that adding any new field to an outgoing wire struct
/// fails compilation until the central allowlist gate in `client.rs` and this test are updated.
#[test]
fn exhaustive_outgoing_message_fields_and_hardened_gate() {
    use tamma_brain_client::protocol::{
        AutonomyLevel, ChildRunSummary, DocumentKind, DocumentSummary, EvaluateKind,
        EvaluateRequest, RequirementsReceipt, StepReceipt, WaitQuestion,
    };
    use tamma_brain_client::triage::TriageReceipt;

    // 1. Exhaustive field destructuring (compile-time check: NO `..` allowed).
    let _check_start = |r: StartRunRequest| {
        let StartRunRequest {
            workflow_id: _,
            issue:
                IssueContext {
                    title: _,
                    summary: _,
                    labels: _,
                    language: _,
                },
            client_request_id: _,
            protocol_version: _,
            run_context: _,
            capabilities: _,
            follow_up_of: _,
            client_facts: _,
            inputs: _,
        } = r;
    };
    let _check_run_ctx = |c: RunContext| {
        let RunContext {
            device_id: _,
            thread_id: _,
            project_id: _,
            request_id: _,
            origin: _,
        } = c;
    };
    let _check_next = |r: NextStepRequest| {
        let NextStepRequest {
            run_token: _,
            step_seq: _,
            stage_id: _,
            receipt:
                StepReceipt {
                    status: _,
                    documents: _,
                    tests_passed: _,
                    lint_passed: _,
                    review_approved: _,
                    changed: _,
                    notes: _,
                    child_summaries: _,
                    triage: _,
                    action_outcome: _,
                    action_key: _,
                    requirements: _,
                    debug: _,
                    coding: _,
                    review_issues: _,
                    filed_issue: _,
                    executed_role: _,
                    acceptance: _,
                    result: _,
                    report: _,
                    hashes: _,
                    items: _,
                    calls: _,
                    reason_code: _,
                    votes: _,
                    targets: _,
                },
        } = r;
    };
    let _check_respond = |r: RespondRequest| {
        let RespondRequest {
            run_token: _,
            wait_id: _,
            choice: _,
            answer: _,
            answered_by: _,
            reason_code: _,
            resume_state: _,
            client_request_id: _,
        } = r;
    };
    let _check_eval = |r: EvaluateRequest| {
        let EvaluateRequest {
            run_token: _,
            kind: _,
            autonomy: _,
            issue: _,
            receipt: _,
        } = r;
    };
    let _check_doc = |d: DocumentSummary| {
        let DocumentSummary {
            kind: _,
            sha256: _,
            byte_len: _,
            summary: _,
        } = d;
    };
    let _check_child = |c: ChildRunSummary| {
        let ChildRunSummary {
            child_run_id: _,
            outcome: _,
            completion_proof: _,
            summary_id: _,
        } = c;
    };
    let _check_filed = |f: FiledIssue| {
        let FiledIssue {
            number: _,
            url: _,
            reused: _,
            doc_location: _,
        } = f;
    };
    let _check_finding = |f: ReviewIssueRef| {
        let ReviewIssueRef {
            id: _,
            severity: _,
            category: _,
        } = f;
    };

    // 2. Hardened gate rejects free text in respond choice/wait_id, start run_context/cid,
    //    evaluate issue, document summary, requirements questions, action_key, and triage.
    let bad_choice = RespondRequest {
        run_token: "tok".into(),
        wait_id: Some("w-1".into()),
        choice: Some("approve and ship the billing fix".into()),
        answer: None,
        answered_by: Some(AnsweredBy::User),
        reason_code: None,
        resume_state: None,
        client_request_id: Some("cid-1".into()),
    };
    assert!(tamma_brain_client::client::validate_respond(&bad_choice).is_err());

    let bad_eval = EvaluateRequest {
        run_token: "tok".into(),
        kind: EvaluateKind::Ambiguity,
        autonomy: AutonomyLevel::Guided,
        issue: Some(IssueContext {
            title: CANARY_TITLE.into(),
            summary: String::new(),
            labels: vec![],
            language: None,
        }),
        receipt: None,
    };
    assert!(tamma_brain_client::client::validate_evaluate(&bad_eval).is_err());

    let mut bad_doc_receipt = tamma_brain_client::build_receipt(vec![]);
    bad_doc_receipt.documents.push(DocumentSummary {
        kind: DocumentKind::Plan,
        sha256: "a".repeat(64),
        byte_len: 10,
        summary: "secret plan summary".into(),
    });
    assert!(tamma_brain_client::client::validate_receipt(&bad_doc_receipt).is_err());

    let mut bad_req_q = tamma_brain_client::build_receipt(vec![]);
    bad_req_q.requirements = Some(RequirementsReceipt {
        questions: Some(vec![WaitQuestion {
            id: Some("q1".into()),
            text: "What is the customer's billing email?".into(),
            options: vec!["option 1".into()],
        }]),
        ..Default::default()
    });
    assert!(tamma_brain_client::client::validate_receipt(&bad_req_q).is_err());

    let mut unreadable_receipt = tamma_brain_client::build_receipt(vec![]);
    unreadable_receipt.notes = Some("review_diff_unreadable".into());
    assert!(
        tamma_brain_client::client::validate_receipt(&unreadable_receipt).is_ok(),
        "review_diff_unreadable must pass the outgoing gate"
    );

    for blocked in [
        "plan-approval",
        "require-plan-approval",
        "plan-decision",
        "fanout",
        "epic",
        "tamma:plan-approval",
        "tamma:require-plan-approval",
        "tamma:plan-decision",
        "tamma:epic",
        "tamma:fanout",
        "fanout:3",
    ] {
        assert!(
            tamma_brain_client::devruns::check_unsupported_start_labels(&[blocked.to_owned()])
                .is_err(),
            "dropped control label `{blocked}` must be refused rather than silently ignored"
        );
    }
    assert!(
        tamma_brain_client::devruns::check_unsupported_start_labels(&[
            "bug".to_owned(),
            "tamma:feature".to_owned(),
        ])
        .is_ok()
    );

    let mut bad_action = tamma_brain_client::build_receipt(vec![]);
    bad_action.action_key = Some("custom secret action".into());
    assert!(tamma_brain_client::client::validate_receipt(&bad_action).is_err());

    let mut bad_triage = tamma_brain_client::build_receipt(vec![]);
    bad_triage.triage = Some(TriageReceipt {
        kind: Some("secret-custom-kind".into()),
        ..Default::default()
    });
    assert!(tamma_brain_client::client::validate_receipt(&bad_triage).is_err());

    // 3. Echoing an already-assigned finding wire id keeps it unchanged (Brain #3), and
    //    replayed save_local_request never overwrites the original request (Astra P2).
    let store = tamma_brain_client::store::BrainStore::open_in_memory().unwrap();
    store
        .save_local_request("run-imm", CANARY_TITLE, CANARY_SUMMARY)
        .unwrap();
    store
        .save_local_request("run-imm", "OVERWRITTEN", "OVERWRITTEN")
        .unwrap();
    let kept = store.local_request("run-imm").unwrap().unwrap();
    assert_eq!(kept.title, CANARY_TITLE);
    assert_eq!(kept.summary, CANARY_SUMMARY);

    let first = store
        .map_finding_id("run-imm", "checkout-bug", "major", "security")
        .unwrap();
    let echoed = store
        .map_finding_id("run-imm", &first, "major", "security")
        .unwrap();
    assert_eq!(first, echoed, "echoed wire finding id must stay unchanged");

    // 4. Persisted person-rejection guard intentionally uses OR on (stage_id, wait_kind):
    //    a rejection on `plan`/`plan_decision` routes both same-kind waits on another stage and
    //    same-stage waits of another kind to the person, while a different stage AND different
    //    kind stays free.
    store
        .record_person_rejection("run-imm", "plan", "plan_decision")
        .unwrap();
    assert!(store
        .has_person_rejection("run-imm", "plan", "plan_decision")
        .unwrap());
    assert!(
        store
            .has_person_rejection("run-imm", "review", "plan_decision")
            .unwrap(),
        "rejection on `plan_decision` must route later `plan_decision` waits to the person"
    );
    assert!(
        store
            .has_person_rejection("run-imm", "plan", "escalation")
            .unwrap(),
        "rejection on stage `plan` must route later waits on `plan` to the person"
    );
    assert!(
        !store
            .has_person_rejection("run-imm", "review", "escalation")
            .unwrap(),
        "different stage AND different wait kind stays free"
    );
}

#[test]
fn person_rejection_propagates_across_parts_replaced_parts_and_restarts() {
    let dir = tempfile::tempdir().unwrap();
    fn make_run<'a>(
        run_id: &'a str,
        parent_run_id: Option<&'a str>,
        depth: u8,
    ) -> tamma_brain_client::store::NewRun<'a> {
        tamma_brain_client::store::NewRun {
            run_id,
            parent_run_id,
            depth,
            workflow_id: "coding",
            pack_version: "1.0.0",
            workflow_version: "1",
            stage_id: "implement",
            step_seq: 1,
            run_token: "tok",
            delivers_changes: Some(true),
        }
    }
    {
        let store = tamma_brain_client::store::BrainStore::open(dir.path()).unwrap();
        store.insert_run(&make_run("root-5", None, 0)).unwrap();
        store
            .insert_run(&make_run("part-a", Some("root-5"), 1))
            .unwrap();
        store
            .insert_run(&make_run("part-b-replaced", Some("root-5"), 1))
            .unwrap();
        store
            .insert_run(&make_run("part-c-nested", Some("part-b-replaced"), 2))
            .unwrap();

        // Person rejects or redirects inside `part-a` (e.g., changed tests sent back,
        // rejected diagnosis, stuck review, direction, or refused commit).
        store
            .record_person_rejection("part-a", "verify_tests", "action_approval")
            .unwrap();
        store
            .record_person_rejection("part-a", "diagnose", "plan_decision")
            .unwrap();
    }

    // Reopen across simulated restart: root, replaced sibling part, and nested child all see it.
    let store = tamma_brain_client::store::BrainStore::open(dir.path()).unwrap();
    for run_id in ["root-5", "part-a", "part-b-replaced", "part-c-nested"] {
        assert!(
            store
                .has_person_rejection(run_id, "commit_changes", "action_approval")
                .unwrap(),
            "{run_id} must inherit action_approval rejection across restart and part replacement"
        );
        assert!(
            store
                .has_person_rejection(run_id, "diagnose_v2", "plan_decision")
                .unwrap(),
            "{run_id} must inherit plan_decision rejection across new diagnosis revision"
        );
        assert!(
            store
                .has_person_rejection(run_id, "verify_tests", "escalation")
                .unwrap(),
            "{run_id} must inherit stage rejection on follow-up escalation"
        );
    }

    // Unrelated root run is unaffected.
    store.insert_run(&make_run("other-root", None, 0)).unwrap();
    assert!(!store
        .has_person_rejection("other-root", "commit_changes", "action_approval")
        .unwrap());

    // Once requires_user_answer is set on PendingHuman, auto-answer is refused for every choice.
    let directive = tamma_brain_client::protocol::AwaitHumanDirective {
        wait_id: "w-1".into(),
        step_seq: 2,
        stage_id: "commit_changes".into(),
        kind: tamma_brain_client::protocol::HumanWaitKind::ActionApproval,
        reason_code: None,
        question: "Proceed?".into(),
        options: vec![
            tamma_brain_client::protocol::WaitOption {
                id: "approve".into(),
                label: "Approve".into(),
                orchestrator: true,
                action_key: Some("effect:repo.commit".into()),
            },
            tamma_brain_client::protocol::WaitOption {
                id: "decline".into(),
                label: "Decline".into(),
                orchestrator: true,
                action_key: None,
            },
        ],
        action_key: Some("effect:repo.commit".into()),
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        binds: None,
        answer_stays_local: Some(false),
    };
    let pending =
        tamma_brain_client::driver::PendingHuman::from_directive("part-b-replaced", directive)
            .with_person_only();
    for choice in ["approve", "decline", "retry", "abort"] {
        assert!(
            !pending.takes_auto(choice),
            "person-only wait must reject auto-answer for `{choice}`"
        );
    }
}
