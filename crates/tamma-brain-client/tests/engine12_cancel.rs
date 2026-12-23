//! Engine 12 integration tests: `HaltCode::Cancelled` (including propagation from a child run
//! through its parent) records `status::CANCELLED` ("Stopped by you.") rather than `halted` or
//! `failed`, while non-cancel halts continue to record `status::HALTED`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_brain_client::client::{build_http, HttpSettings, RemoteWorkflowBrain};
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    CallOutcome, ExactCallExecutor, RemoteRunDriver, RetryPolicy, StepContext,
};
use tamma_brain_client::protocol::{
    start_capabilities, ExactCall, IssueContext, ModelTier, Role, StartRunRequest, StepDirective,
    PROTOCOL_VERSION_V2,
};
use tamma_brain_client::store::{status, BrainStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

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

                let next = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("scripted response");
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

struct OkExecutor;

impl ExactCallExecutor for OkExecutor {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }
}

fn plain_directive(stage_id: &str, step_seq: u32) -> StepDirective {
    StepDirective {
        step_id: format!("step-{stage_id}-{step_seq}"),
        step_seq,
        stage_id: stage_id.into(),
        pack_version: "sample@1.0.0".into(),
        workflow_version: "1.0.0".into(),
        role: Role::Planner,
        recommended_tier: ModelTier::Fast,
        compiled_brief: "Do the sample step.".into(),
        acceptance_checks: Vec::new(),
        exact_calls: Vec::new(),
        max_retries: 0,
        directive_hash: "a".repeat(64),
        expires_at_ms: u64::MAX,
        watermark_id: "wm-cancel".into(),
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
    }
}

fn new_client(url: &str, store: Arc<BrainStore>) -> (tempfile::TempDir, RemoteWorkflowBrain) {
    store.set_enabled(true).unwrap();
    store.accept_workflow_consent().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vault = tamma_brain_client::MemorySeatVault::new();
    let device = Arc::new(DeviceIdentity::load_or_create(dir.path(), &vault).unwrap());
    let http = build_http(&HttpSettings::default()).unwrap();
    let client = RemoteWorkflowBrain::new(
        http,
        url.to_owned(),
        device,
        Some(Zeroizing::new("test-seat-jwt".into())),
        store,
    );
    (dir, client)
}

#[tokio::test]
async fn cancelled_halt_propagates_as_cancelled_across_child_and_parent_while_other_halts_stay_halted(
) {
    let parent_step = plain_directive("prepare", 1);
    let child_step = plain_directive("child_work", 1);

    // 1. Parent starts -> executes `prepare` -> spawns child -> child halts with `cancelled`
    //    -> parent sends child fan-in proof -> parent halts with `cancelled` (empty message ->
    //    default "Stopped by you.").
    let brain = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-parent-cancel",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-parent-0",
            "directive": parent_step,
            "delivers_changes": false
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-parent-1",
            "decision": {
                "kind": "spawn_sub_workflows",
                "body": {
                    "step_seq": 2,
                    "stage_id": "run_child",
                    "await_all": true,
                    "children": [{
                        "child_run_id": "run-child-cancel",
                        "child_run_token": "tok-child-0",
                        "workflow_id": "sample-child",
                        "role": "developer",
                        "depth": 1,
                        "directive": child_step
                    }]
                }
            }
        }),
        // Child's next-step returns `halt { code: "cancelled" }`.
        json!({
            "protocol_version": "v2",
            "run_token": "tok-child-final",
            "decision": {
                "kind": "halt",
                "body": {
                    "code": "cancelled",
                    "message": "Stopped by the person."
                }
            }
        }),
        // Parent's fan-in next-step returns `halt { code: "cancelled", message: "" }`.
        json!({
            "protocol_version": "v2",
            "run_token": "tok-parent-final",
            "decision": {
                "kind": "halt",
                "body": {
                    "code": "cancelled",
                    "message": ""
                }
            }
        }),
    ])
    .await;

    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let (_dir, client) = new_client(&brain.url, store.clone());
    let driver = RemoteRunDriver::new(
        client,
        store.clone(),
        Arc::new(OkExecutor),
        CancellationToken::new(),
    )
    .with_retry(RetryPolicy {
        attempts: 1,
        base: std::time::Duration::from_millis(1),
        max: std::time::Duration::from_millis(1),
    });

    let req = StartRunRequest {
        workflow_id: "sample-parent".into(),
        issue: IssueContext {
            title: "Cancel propagation test".into(),
            summary: String::new(),
            labels: Vec::new(),
            language: None,
        },
        client_request_id: Some("req-cancel-1".into()),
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
        inputs: BTreeMap::new(),
    };
    let (started, _) = driver.start(&req).await.unwrap();
    let outcome = driver
        .drive(
            started.run_id.clone(),
            started.run_token,
            started.directive,
            0,
        )
        .await;

    // Outcome reports `cancelled` (not `halted` or `failed`) so workflow rows and UI show user stop.
    assert_eq!(outcome.status(), status::CANCELLED);
    let child_row = store.run("run-child-cancel").unwrap().unwrap();
    assert_eq!(child_row.status, status::CANCELLED);
    assert_eq!(child_row.escalation_code.as_deref(), Some("cancelled"));

    let parent_row = store.run("run-parent-cancel").unwrap().unwrap();
    assert_eq!(parent_row.status, status::CANCELLED);
    assert_eq!(parent_row.escalation_code.as_deref(), Some("cancelled"));
    assert_eq!(
        parent_row.escalation_message.as_deref(),
        Some("Stopped by you.")
    );

    // Fan-in receipt still carried the child's signed completion proof to the parent cell.
    let reqs = brain.take_requests();
    assert_eq!(reqs.len(), 4);
    let fan_in = &reqs[3].1["receipt"]["child_summaries"];
    assert_eq!(fan_in[0]["child_run_id"], "run-child-cancel");
    assert_eq!(fan_in[0]["outcome"], "halted");
    assert_eq!(fan_in[0]["completion_proof"], "tok-child-final");

    // 2. Non-cancel halt (`wait_expired`) still records `status::HALTED`.
    let brain2 = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-expired-1",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-exp-0",
            "directive": plain_directive("work", 1),
            "delivers_changes": false
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-exp-final",
            "decision": {
                "kind": "halt",
                "body": {
                    "code": "wait_expired",
                    "message": "Wait timed out."
                }
            }
        }),
    ])
    .await;
    let (_dir2, client2) = new_client(&brain2.url, store.clone());
    let driver2 = RemoteRunDriver::new(
        client2,
        store.clone(),
        Arc::new(OkExecutor),
        CancellationToken::new(),
    )
    .with_retry(RetryPolicy {
        attempts: 1,
        base: std::time::Duration::from_millis(1),
        max: std::time::Duration::from_millis(1),
    });
    let (started2, _) = driver2
        .start(&StartRunRequest {
            client_request_id: Some("req-exp-1".into()),
            ..req
        })
        .await
        .unwrap();
    let outcome2 = driver2
        .drive(
            started2.run_id.clone(),
            started2.run_token,
            started2.directive,
            0,
        )
        .await;
    assert_eq!(outcome2.status(), status::HALTED);
    assert_eq!(
        store.run("run-expired-1").unwrap().unwrap().status,
        status::HALTED
    );
}

#[tokio::test]
async fn trailing_tracker_file_issue_after_calls_preserve_done_and_denied_action_outcome() {
    use tamma_brain_client::driver::CallStatus;
    use tamma_brain_client::protocol::{ActionOutcome, FiledIssue};

    struct TrailingTrackerExec {
        deny: bool,
    }

    impl ExactCallExecutor for TrailingTrackerExec {
        fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
            match call {
                ExactCall::ProviderTurn { .. } => CallOutcome::default(),
                ExactCall::TrackerAction { action, .. } if action == "file_issue" => {
                    if self.deny {
                        CallOutcome {
                            action_outcome: Some(ActionOutcome::Denied),
                            ..CallOutcome::blocked("tracker_action.denied")
                        }
                    } else {
                        CallOutcome {
                            status: CallStatus::Succeeded,
                            action_outcome: Some(ActionOutcome::Done),
                            filed_issue: Some(FiledIssue {
                                number: 42,
                                url: Some("https://github.com/acme/app/issues/42".into()),
                                reused: false,
                                doc_location: "none".into(),
                            }),
                            ..CallOutcome::default()
                        }
                    }
                }
                other => panic!("unexpected call {other:?}"),
            }
        }
    }

    for (deny, expected_outcome, expected_call_status, expected_receipt_status) in [
        (false, "done", "done", "succeeded"),
        (true, "denied", "denied", "failed"),
    ] {
        let mut d = plain_directive("review_and_file", 1);
        d.exact_calls = vec![
            ExactCall::ProviderTurn {
                role: Role::Reviewer,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: None,
                timeout_ms: None,
                skill: None,
            },
            ExactCall::TrackerAction {
                action: "file_issue".into(),
                params: Some(json!({
                    "title": "Follow-up task",
                    "body": "Details of the follow-up task."
                })),
            },
        ];
        d.after_calls = Some(1);

        let brain = ScriptedBrain::start(vec![
            json!({
                "protocol_version": "v2",
                "run_id": format!("run-trailing-{deny}"),
                "pack_version": "sample@1.0.0",
                "workflow_version": "1.0.0",
                "run_token": "tok-0",
                "directive": d,
                "delivers_changes": false
            }),
            json!({
                "protocol_version": "v2",
                "run_token": "tok-end",
                "decision": {
                    "kind": "complete",
                    "body": {
                        "run_id": format!("run-trailing-{deny}"),
                        "steps_executed": 1,
                        "receipt_chain_hash": "b".repeat(64)
                    }
                }
            }),
        ])
        .await;

        let store = Arc::new(BrainStore::open_in_memory().unwrap());
        let (_dir, client) = new_client(&brain.url, store.clone());
        let driver = RemoteRunDriver::new(
            client,
            store,
            Arc::new(TrailingTrackerExec { deny }),
            CancellationToken::new(),
        )
        .with_retry(RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        });
        let req = StartRunRequest {
            workflow_id: "sample-flow".into(),
            issue: IssueContext {
                title: "Trailing file_issue".into(),
                summary: String::new(),
                labels: Vec::new(),
                language: None,
            },
            client_request_id: Some(format!("req-trailing-{deny}")),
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
            inputs: BTreeMap::new(),
        };
        let (started, _) = driver.start(&req).await.unwrap();
        let _ = driver
            .drive(started.run_id, started.run_token, started.directive, 0)
            .await;

        let reqs = brain.take_requests();
        assert_eq!(reqs.len(), 2);
        let receipt = &reqs[1].1["receipt"];
        assert_eq!(receipt["status"], expected_receipt_status);
        assert_eq!(receipt["action_outcome"], expected_outcome);
        assert!(receipt.get("action_key").is_none());
        assert_eq!(
            receipt["calls"],
            json!([{"id": "call-0", "status": expected_call_status}])
        );
        if deny {
            assert!(receipt.get("filed_issue").is_none());
        } else {
            assert_eq!(receipt["filed_issue"]["number"], 42);
        }
    }
}
