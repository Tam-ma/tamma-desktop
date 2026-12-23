//! End-to-end integration tests for Engine 9 `calls_and_fill`:
//! - `brief_fill` & `tracker_action.params` local template filling (`{input.x}`, `{stage.field}`)
//! - `after_calls` -> `StepReceipt.calls` (`call-0..N`, skipping remaining calls on refusal/failure)
//! - Wait `reads_stages`, `question_fill`, `questions_from` (`dedupe: true`), `answer_stays_local`,
//!   and `answer_not_shown` (`reason_code` + `answered_by: "auto"`)
//! - Outbound `calls`, `reason_code`, and `respond` validation.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_brain_client::client::RemoteWorkflowBrain;
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    CallOutcome, CallStatus, ExactCallExecutor, HumanAnswer, HumanWaits, RemoteRunDriver,
    RetryPolicy, StepContext,
};
use tamma_brain_client::error::BrainClientError;
use tamma_brain_client::fill::LocalStageOutput;
use tamma_brain_client::protocol::{
    start_capabilities, ActionOutcome, AfterCallStatus, AnsweredBy, AwaitHumanDirective,
    CallResult, ExactCall, HumanWaitKind, IssueContext, ModelTier, NextStepRequest, ReportValue,
    RespondRequest, Role, StartRunRequest, StepDirective, StepReceipt, WaitOption,
    CAPABILITY_CALLS_AND_FILL, HEADER_CLIENT_CAPABILITIES, PROTOCOL_VERSION_V2,
};
use tamma_brain_client::store::BrainStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

fn step_directive(
    stage_id: &str,
    step_seq: u32,
    calls: Vec<ExactCall>,
    brief_fill: Option<Value>,
    after_calls: Option<u32>,
) -> StepDirective {
    StepDirective {
        step_id: format!("step-{step_seq}"),
        step_seq,
        stage_id: stage_id.into(),
        pack_version: "sample@1.0.0".into(),
        workflow_version: "1.0.0".into(),
        role: Role::Implementer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("Fallback brief for {stage_id}."),
        acceptance_checks: Vec::new(),
        exact_calls: calls,
        max_retries: 0,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-e9".into(),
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
        brief_fill,
        after_calls,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    }
}

struct ScriptedBrain {
    url: String,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl ScriptedBrain {
    async fn start(responses: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_bg = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let Some(end) = header_end else { continue };
                let head = String::from_utf8_lossy(&buf[..end]);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let body: Value =
                    serde_json::from_slice(&buf[end..end + content_len]).unwrap_or(Value::Null);
                reqs_bg.lock().unwrap().push((path, body));

                let next = queue.lock().unwrap().pop_front().unwrap_or_else(|| {
                    json!({
                        "protocol_version": "v2",
                        "run_token": "tok-end",
                        "decision": {
                            "kind": "complete",
                            "body": {
                                "run_id": "run-e9",
                                "steps_executed": 1,
                                "receipt_chain_hash": "c".repeat(64)
                            }
                        }
                    })
                });
                let payload = serde_json::to_vec(&next).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&payload).await;
            }
        });
        Self {
            url: format!("http://{addr}"),
            requests,
        }
    }

    fn take_requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }
}

fn new_driver(url: &str, exec: Arc<dyn ExactCallExecutor>) -> (tempfile::TempDir, RemoteRunDriver) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(BrainStore::open(&dir.path().join("brain.sqlite")).unwrap());
    store.accept_workflow_consent().unwrap();
    let device = Arc::new(DeviceIdentity::ephemeral().unwrap());
    let http = reqwest::Client::builder().build().unwrap();
    let brain = RemoteWorkflowBrain::new(
        http,
        url.to_owned(),
        device,
        Some(Zeroizing::new("h.e30.s".to_owned())),
        store.clone(),
    );
    let driver = RemoteRunDriver::new(brain, store, exec, CancellationToken::new()).with_retry(
        RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(5),
        },
    );
    (dir, driver)
}

fn start_req(inputs: BTreeMap<String, ReportValue>) -> StartRunRequest {
    StartRunRequest {
        workflow_id: "sample-e9".into(),
        issue: IssueContext {
            title: "Sample issue".into(),
            summary: String::new(),
            labels: Vec::new(),
            language: None,
        },
        client_request_id: Some("req-e9-1".into()),
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        run_context: Some(tamma_brain_client::protocol::RunContext {
            device_id: "dev-1".into(),
            thread_id: "t-1".into(),
            project_id: None,
            request_id: None,
            origin: tamma_brain_client::protocol::RunOrigin::Chat,
        }),
        capabilities: Some(start_capabilities()),
        follow_up_of: None,
        client_facts: None,
        inputs,
    }
}

#[tokio::test]
async fn brief_fill_param_fill_and_after_calls_execute_and_report_calls_accurately() {
    assert!(start_capabilities()
        .iter()
        .any(|c| c == CAPABILITY_CALLS_AND_FILL));
    assert!(HEADER_CLIENT_CAPABILITIES.contains(CAPABILITY_CALLS_AND_FILL));

    struct ShipExec {
        seen_briefs: Mutex<Vec<String>>,
        seen_params: Mutex<Vec<Value>>,
        fail_second_after: bool,
    }
    impl ExactCallExecutor for ShipExec {
        fn local_stage_output(&self, _run_id: &str, stage_id: &str) -> LocalStageOutput {
            if stage_id == "plan" {
                LocalStageOutput::Present(r#"{"files": 3}"#.into())
            } else {
                LocalStageOutput::Missing
            }
        }
        fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
            match call {
                ExactCall::ProviderTurn { .. } => {
                    self.seen_briefs
                        .lock()
                        .unwrap()
                        .push(ctx.directive.compiled_brief.clone());
                    CallOutcome::default()
                }
                ExactCall::GitAction { .. } => CallOutcome::default(),
                ExactCall::TrackerAction { params, .. } => {
                    if let Some(p) = params {
                        self.seen_params.lock().unwrap().push(p.clone());
                    }
                    if self.fail_second_after {
                        CallOutcome {
                            status: CallStatus::Blocked,
                            action_outcome: Some(ActionOutcome::NeedsApproval),
                            ..Default::default()
                        }
                    } else {
                        CallOutcome::default()
                    }
                }
                _ => CallOutcome::default(),
            }
        }
    }

    let ship_dir = step_directive(
        "ship",
        1,
        vec![
            ExactCall::ProviderTurn {
                role: Role::Implementer,
                tier: ModelTier::Balanced,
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
            ExactCall::TrackerAction {
                action: "labels.write".into(),
                params: Some(json!({"labels": ["tamma:docs", {"fill": "{input.label}"}]})),
            },
            ExactCall::GitAction {
                action_key: "push".into(),
                base_ref: None,
                allow_detached: None,
            },
        ],
        Some(json!({"fill": "Ship {plan.files} files for {input.size}."})),
        Some(3),
    );

    let brain = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_id": "run-ship-1",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-1",
        "directive": ship_dir
    })])
    .await;

    let exec = Arc::new(ShipExec {
        seen_briefs: Mutex::new(Vec::new()),
        seen_params: Mutex::new(Vec::new()),
        fail_second_after: true,
    });
    let (_tmp, driver) = new_driver(&brain.url, exec.clone());
    let mut inputs = BTreeMap::new();
    inputs.insert("size".into(), ReportValue::Text("large".into()));
    inputs.insert("label".into(), ReportValue::Text("tamma:p2".into()));

    let (started, _) = driver.start(&start_req(inputs)).await.unwrap();
    driver
        .drive(started.run_id, started.run_token, started.directive, 0)
        .await;

    // Brief and tracker params were filled locally on device.
    assert_eq!(
        *exec.seen_briefs.lock().unwrap(),
        vec!["Ship 3 files for large."]
    );
    assert_eq!(
        *exec.seen_params.lock().unwrap(),
        vec![json!({"labels": ["tamma:docs", "tamma:p2"]})]
    );

    // Trailing call 0 succeeded, call 1 needed approval, call 2 was skipped.
    let reqs = brain.take_requests();
    let receipt = &reqs[1].1["receipt"];
    assert_eq!(receipt["status"], "failed", "{receipt}");
    assert_eq!(
        receipt["calls"],
        json!([
            {"id": "call-0", "status": "done"},
            {"id": "call-1", "status": "needs_approval"},
            {"id": "call-2", "status": "skipped"}
        ])
    );
}

#[tokio::test]
async fn wait_fill_questions_from_answer_stays_local_and_answer_not_shown() {
    struct WaitExec {
        plan_output: LocalStageOutput,
        local_answers: Mutex<Vec<(String, String, String)>>,
    }
    impl ExactCallExecutor for WaitExec {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            CallOutcome::default()
        }
        fn local_stage_output(&self, _run_id: &str, stage_id: &str) -> LocalStageOutput {
            if stage_id == "plan" {
                self.plan_output.clone()
            } else {
                LocalStageOutput::Missing
            }
        }
        fn on_local_wait_answer(
            &self,
            _run_id: &str,
            stage_id: &str,
            _wait_id: &str,
            choice: &str,
            answer: &str,
        ) -> tamma_brain_client::BrainResult<()> {
            self.local_answers.lock().unwrap().push((
                stage_id.to_owned(),
                choice.to_owned(),
                answer.to_owned(),
            ));
            Ok(())
        }
    }

    let make_wait = || AwaitHumanDirective {
        wait_id: "w-fill".into(),
        step_seq: 2,
        stage_id: "ask_tidy".into(),
        kind: HumanWaitKind::PlanDecision,
        reason_code: None,
        question: "Fallback?".into(),
        options: vec![
            WaitOption {
                id: "yes".into(),
                label: "Yes".into(),
            },
            WaitOption {
                id: "no".into(),
                label: "No".into(),
            },
        ],
        action_key: None,
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        timeout: None,
        binds: None,
        evidence_stage_id: None,
        question_fill: Some(json!({"fill": "Tidy {plan.files} files?"})),
        questions_from: Some(json!({"stage": "plan", "field": "questions", "dedupe": true})),
        reads_stages: vec!["plan".into()],
        answer_stays_local: Some(true),
    };

    // Case 1: Local stage output present -> filled question + deduped questions shown; free-text
    // answer stays local and NEVER crosses `/v1/workflows/respond`.
    let b1 = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-wait-ok",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": step_directive("plan", 1, vec![], None, None)
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": { "kind": "await_human", "body": make_wait() }
        }),
    ])
    .await;
    let e1 = Arc::new(WaitExec {
        plan_output: LocalStageOutput::Present(
            r#"{"files": 5, "questions": ["Keep logs?", "keep logs?", "Rotate keys?"]}"#.into(),
        ),
        local_answers: Mutex::new(Vec::new()),
    });
    let waits = HumanWaits::default();
    let (_tmp1, drv1) = new_driver(&b1.url, e1.clone());
    let drv1 = drv1.with_human_waits(waits.clone());
    let task = tokio::spawn(async move {
        let (s, _) = drv1.start(&start_req(BTreeMap::new())).await.unwrap();
        drv1.drive(s.run_id, s.run_token, s.directive, 0).await
    });
    for _ in 0..50 {
        if !waits.all().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let shown = waits.all();
    assert_eq!(shown.len(), 1);
    assert!(
        shown[0].question.contains("Tidy 5 files?"),
        "{}",
        shown[0].question
    );
    assert!(shown[0].question.contains("- Keep logs?"));
    assert!(shown[0].question.contains("- Rotate keys?"));
    // Deduplicated: "keep logs?" appears only once.
    assert_eq!(
        shown[0]
            .question
            .to_ascii_lowercase()
            .matches("keep logs?")
            .count(),
        1
    );

    let secret_answer = "PRIVATE_LOCAL_ANSWER_CANARY_42";
    waits
        .answer(
            "run-wait-ok",
            HumanAnswer {
                wait_id: "w-fill".into(),
                choice: "yes".into(),
                answer: Some(Zeroizing::new(secret_answer.into())),
                answered_by: AnsweredBy::User,
            },
        )
        .await
        .unwrap();
    task.await.unwrap();

    // Persisted locally AND stripped from wire `/respond`.
    assert_eq!(
        *e1.local_answers.lock().unwrap(),
        vec![("ask_tidy".into(), "yes".into(), secret_answer.into())]
    );
    let respond_req = b1
        .take_requests()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/respond")
        .expect("/respond sent");
    assert!(
        respond_req.1.get("answer").is_none(),
        "answer_stays_local must strip answer from wire: {}",
        respond_req.1
    );
    assert_eq!(respond_req.1["choice"], "yes");

    // Case 2: Missing stage output -> wait is NEVER shown; `answer_not_shown` sent automatically.
    let b2 = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-wait-miss",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": step_directive("plan", 1, vec![], None, None)
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": { "kind": "await_human", "body": make_wait() }
        }),
    ])
    .await;
    let e2 = Arc::new(WaitExec {
        plan_output: LocalStageOutput::Missing,
        local_answers: Mutex::new(Vec::new()),
    });
    let waits2 = HumanWaits::default();
    let (_tmp2, drv2) = new_driver(&b2.url, e2);
    let drv2 = drv2.with_human_waits(waits2.clone());
    let (s2, _) = drv2.start(&start_req(BTreeMap::new())).await.unwrap();
    drv2.drive(s2.run_id, s2.run_token, s2.directive, 0).await;
    assert!(waits2.all().is_empty());
    let not_shown_req = b2
        .take_requests()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/respond")
        .expect("answer_not_shown sent");
    assert_eq!(not_shown_req.1["wait_id"], "w-fill");
    assert_eq!(not_shown_req.1["reason_code"], "missing_stage_output");
    assert_eq!(not_shown_req.1["answered_by"], "auto");
    assert!(not_shown_req.1.get("choice").is_none());
}

#[tokio::test]
async fn outbound_validators_reject_malformed_calls_and_respond_reason_code() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(BrainStore::open(&dir.path().join("brain.sqlite")).unwrap());
    store.accept_workflow_consent().unwrap();
    let device = Arc::new(DeviceIdentity::ephemeral().unwrap());
    let http = reqwest::Client::builder().build().unwrap();
    let brain = RemoteWorkflowBrain::new(
        http,
        "http://127.0.0.1:1".to_owned(),
        device,
        Some(Zeroizing::new("h.e30.s".to_owned())),
        store,
    );

    // Gap in call IDs rejected before network.
    let mut receipt: StepReceipt = serde_json::from_value(json!({"status": "failed"})).unwrap();
    receipt.calls = Some(vec![
        CallResult {
            id: "call-0".into(),
            status: AfterCallStatus::Done,
        },
        CallResult {
            id: "call-2".into(),
            status: AfterCallStatus::Skipped,
        },
    ]);
    let err = brain
        .next_step(&NextStepRequest {
            run_token: "tok".into(),
            step_seq: 1,
            stage_id: "ship".into(),
            receipt,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, BrainClientError::Invalid(_)), "{err:?}");

    // Respond carrying BOTH choice and reason_code rejected before network.
    let err_both = brain
        .respond(&RespondRequest {
            run_token: "tok".into(),
            wait_id: Some("w1".into()),
            choice: Some("yes".into()),
            answer: None,
            answered_by: Some(AnsweredBy::Auto),
            reason_code: Some("missing_stage_output".into()),
            resume_state: None,
            client_request_id: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err_both, BrainClientError::Invalid(_)),
        "{err_both:?}"
    );

    // Respond carrying reason_code alongside answer or resume_state is also rejected.
    let err_with_answer = brain
        .respond(&RespondRequest {
            run_token: "tok".into(),
            wait_id: Some("w1".into()),
            choice: None,
            answer: Some("private text".into()),
            answered_by: Some(AnsweredBy::Auto),
            reason_code: Some("missing_stage_output".into()),
            resume_state: None,
            client_request_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err_with_answer, BrainClientError::Invalid(_)));

    let err_with_resume = brain
        .respond(&RespondRequest {
            run_token: "tok".into(),
            wait_id: Some("w1".into()),
            choice: None,
            answer: None,
            answered_by: Some(AnsweredBy::Auto),
            reason_code: Some("missing_stage_output".into()),
            resume_state: Some(tamma_brain_client::protocol::ResumeState::Interrupted),
            client_request_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err_with_resume, BrainClientError::Invalid(_)));
}

#[tokio::test]
async fn edge_cases_reject_triage_after_calls_oversized_calls_for_each_after_calls_and_overlong_questions(
) {
    use tamma_brain_client::driver::ForEachTargetSource;
    use tamma_brain_client::protocol::{ForEachMode, ForEachOnError, ForEachSpec};

    struct DefaultPersistExec {
        ran: Mutex<usize>,
        wait_note_text: Option<String>,
        plan_output: LocalStageOutput,
    }
    impl ExactCallExecutor for DefaultPersistExec {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            *self.ran.lock().unwrap() += 1;
            CallOutcome::default()
        }
        fn for_each_targets(&self, _run_id: &str, _from_stage: &str) -> ForEachTargetSource {
            ForEachTargetSource::Targets(vec!["svc-a".into(), "svc-b".into()])
        }
        fn local_stage_output(&self, _run_id: &str, _stage_id: &str) -> LocalStageOutput {
            self.plan_output.clone()
        }
        fn wait_note(&self, _wait: &AwaitHumanDirective) -> Option<String> {
            self.wait_note_text.clone()
        }
    }

    // 1. Default `on_local_wait_answer` fails closed (never silently discards).
    let default_exec = DefaultPersistExec {
        ran: Mutex::new(0),
        wait_note_text: None,
        plan_output: LocalStageOutput::Missing,
    };
    assert!(matches!(
        default_exec.on_local_wait_answer("r", "s", "w", "yes", "secret"),
        Err(BrainClientError::Local(_))
    ));

    // 2. Triage stage + `after_calls` fails closed before executing any call.
    let triage_dir = step_directive(
        "triage.mark",
        1,
        vec![ExactCall::GitAction {
            action_key: "commit".into(),
            base_ref: None,
            allow_detached: None,
        }],
        None,
        Some(1),
    );
    let b_triage = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_id": "run-triage-ac",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-1",
        "directive": triage_dir
    })])
    .await;
    let e_triage = Arc::new(DefaultPersistExec {
        ran: Mutex::new(0),
        wait_note_text: None,
        plan_output: LocalStageOutput::Missing,
    });
    let (_t1, d_triage) = new_driver(&b_triage.url, e_triage.clone());
    let (s, _) = d_triage.start(&start_req(BTreeMap::new())).await.unwrap();
    d_triage.drive(s.run_id, s.run_token, s.directive, 0).await;
    assert_eq!(*e_triage.ran.lock().unwrap(), 0);
    assert_eq!(b_triage.take_requests()[1].1["receipt"]["status"], "failed");

    // 3. Oversized call list (17 calls > MAX_EXACT_CALLS=16) with `after_calls: 1` fails closed.
    let mut seventeen_calls = Vec::new();
    for _ in 0..17 {
        seventeen_calls.push(ExactCall::GitAction {
            action_key: "commit".into(),
            base_ref: None,
            allow_detached: None,
        });
    }
    let over_dir = step_directive("ship", 1, seventeen_calls, None, Some(1));
    let b_over = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_id": "run-over-ac",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-1",
        "directive": over_dir
    })])
    .await;
    let e_over = Arc::new(DefaultPersistExec {
        ran: Mutex::new(0),
        wait_note_text: None,
        plan_output: LocalStageOutput::Missing,
    });
    let (_t2, d_over) = new_driver(&b_over.url, e_over.clone());
    let (s2, _) = d_over.start(&start_req(BTreeMap::new())).await.unwrap();
    d_over.drive(s2.run_id, s2.run_token, s2.directive, 0).await;
    assert_eq!(*e_over.ran.lock().unwrap(), 0);
    assert_eq!(
        b_over.take_requests()[1].1["receipt"]["reason_code"],
        "calls_incomplete"
    );

    // 4. `for_each` + `after_calls` fails closed before executing target-0.
    let mut fe_ac = step_directive(
        "apply",
        1,
        vec![ExactCall::TrackerAction {
            action: "labels.write".into(),
            params: Some(json!({"label": {"fill": "{input.label}"}})),
        }],
        None,
        Some(1),
    );
    fe_ac.for_each = Some(ForEachSpec {
        from_stage: "find".into(),
        max: 4,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    });
    let b_fe = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_id": "run-fe-ac",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-1",
        "directive": fe_ac
    })])
    .await;
    let e_fe = Arc::new(DefaultPersistExec {
        ran: Mutex::new(0),
        wait_note_text: None,
        plan_output: LocalStageOutput::Missing,
    });
    let (_t3, d_fe) = new_driver(&b_fe.url, e_fe.clone());
    let (s3, _) = d_fe.start(&start_req(BTreeMap::new())).await.unwrap();
    d_fe.drive(s3.run_id, s3.run_token, s3.directive, 0).await;
    assert_eq!(*e_fe.ran.lock().unwrap(), 0);
    assert_eq!(
        b_fe.take_requests()[1].1["receipt"]["reason_code"],
        "calls_incomplete"
    );

    // 5. Filled question exceeding `MAX_QUESTION_CHARS` (1000) sends `answer_not_shown` with
    //    `fill_too_long` instead of silently truncating the displayed wait.
    let long_val = "q".repeat(1_200);
    let wait_long = AwaitHumanDirective {
        wait_id: "w-long".into(),
        step_seq: 2,
        stage_id: "ask".into(),
        kind: HumanWaitKind::PlanDecision,
        reason_code: None,
        question: "Fallback?".into(),
        options: vec![WaitOption {
            id: "yes".into(),
            label: "Yes".into(),
        }],
        action_key: None,
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        timeout: None,
        binds: None,
        evidence_stage_id: None,
        question_fill: Some(json!({"fill": "Approve {plan.detail}?"})),
        questions_from: None,
        reads_stages: vec!["plan".into()],
        answer_stays_local: None,
    };
    let b_long = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-q-long",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": step_directive("plan", 1, vec![], None, None)
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": { "kind": "await_human", "body": wait_long }
        }),
    ])
    .await;
    let e_long = Arc::new(DefaultPersistExec {
        ran: Mutex::new(0),
        wait_note_text: None,
        plan_output: LocalStageOutput::Present(json!({"detail": long_val}).to_string()),
    });
    let waits_long = HumanWaits::default();
    let (_t4, d_long) = new_driver(&b_long.url, e_long);
    let d_long = d_long.with_human_waits(waits_long.clone());
    let (s4, _) = d_long.start(&start_req(BTreeMap::new())).await.unwrap();
    d_long.drive(s4.run_id, s4.run_token, s4.directive, 0).await;
    assert!(waits_long.all().is_empty());
    let resp = b_long
        .take_requests()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/respond")
        .expect("fill_too_long sent");
    assert_eq!(resp.1["reason_code"], "fill_too_long");
    assert_eq!(resp.1["answered_by"], "auto");
}
