//! Engine 11 integration tests: `count_targets`, `for_each_flows` (parallel/sequential,
//! target-order merging with `merge_conflict` + `child_summaries` marking the conflicted child
//! `completed`, `on_error: stop`, partial retry, restart `child_states`, outbound validation,
//! and `"for_each_flows"` start capability).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_brain_client::client::{build_http, HttpSettings, RemoteWorkflowBrain};
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    CallOutcome, ExactCallExecutor, ForEachTargetSource, MergeChildResult, RemoteRunDriver,
    RetryPolicy, RunOutcome, StepContext,
};
use tamma_brain_client::protocol::{
    capabilities_for, validate_outbound_for_each_flows, validate_outbound_targets, ChildOutcome,
    ChildRunSummary, ExactCall, IssueContext, ItemOutcome, ItemStatus, ModelTier, NextStepRequest,
    ReceiptStatus, Role, StartRunRequest, StepDirective, StepReceipt, CAPABILITY_FOR_EACH_FLOWS,
    HEADER_CLIENT_CAPABILITIES, MAX_TARGETS, PROTOCOL_VERSION_V2,
};
use tamma_brain_client::store::{status, BrainStore, NewRun, RunUpdate};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

struct ScriptedBrain {
    url: String,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl ScriptedBrain {
    async fn start_with<F>(handler: F) -> Self
    where
        F: Fn(&str, &Value) -> Value + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_bg = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let handler = handler.clone();
                let reqs_bg = reqs_bg.clone();
                tokio::spawn(async move {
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
                    let Some(end) = header_end else { return };
                    let head = String::from_utf8_lossy(&buf[..end]);
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_owned();
                    let body: Value =
                        serde_json::from_slice(&buf[end..end + content_len]).unwrap_or(Value::Null);
                    reqs_bg.lock().unwrap().push((path.clone(), body.clone()));

                    let next = handler(&path, &body);
                    let payload = serde_json::to_vec(&next).unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(&payload).await;
                });
            }
        });
        Self {
            url: format!("http://{addr}"),
            requests,
        }
    }

    async fn start(responses: Vec<Value>) -> Self {
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        Self::start_with(move |_, _| {
            queue
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted response")
        })
        .await
    }

    fn take_requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }
}

fn plain_directive(stage_id: &str, step_seq: u32, count_targets: Option<bool>) -> StepDirective {
    StepDirective {
        step_id: format!("step-{stage_id}-{step_seq}"),
        step_seq,
        stage_id: stage_id.into(),
        pack_version: "sample@1.0.0".into(),
        workflow_version: "1.0.0".into(),
        role: Role::Planner,
        recommended_tier: ModelTier::Fast,
        compiled_brief: format!("Run {stage_id}."),
        acceptance_checks: Vec::new(),
        exact_calls: Vec::new(),
        max_retries: 0,
        directive_hash: "a".repeat(64),
        expires_at_ms: u64::MAX,
        watermark_id: "wm-e11".into(),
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
        count_targets,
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

fn start_request(req_id: &str) -> StartRunRequest {
    StartRunRequest {
        workflow_id: "sample-parent".into(),
        issue: IssueContext {
            title: "Engine 11 test".into(),
            summary: String::new(),
            labels: Vec::new(),
            language: None,
        },
        client_request_id: Some(req_id.into()),
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        run_context: None,
        capabilities: capabilities_for(Some(PROTOCOL_VERSION_V2)),
        follow_up_of: None,
        client_facts: None,
        inputs: BTreeMap::new(),
    }
}

struct ForEachFlowsMockExec {
    targets: Vec<String>,
    conflict_targets: Vec<String>,
    merge_order: Arc<Mutex<Vec<String>>>,
    cleaned_up: Arc<Mutex<Vec<String>>>,
    executed_runs: Arc<Mutex<Vec<String>>>,
}

impl ExactCallExecutor for ForEachFlowsMockExec {
    fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        self.executed_runs
            .lock()
            .unwrap()
            .push(ctx.run_id.to_owned());
        CallOutcome::default()
    }

    fn for_each_targets(&self, _run_id: &str, _from_stage: &str) -> ForEachTargetSource {
        ForEachTargetSource::Targets(self.targets.clone())
    }

    fn merge_for_each_child(
        &self,
        _parent_run_id: &str,
        _stage_id: &str,
        _child_run_id: &str,
        target_id: &str,
    ) -> MergeChildResult {
        self.merge_order.lock().unwrap().push(target_id.to_owned());
        if self.conflict_targets.iter().any(|t| t == target_id) {
            MergeChildResult::Conflict
        } else {
            MergeChildResult::Merged
        }
    }

    fn cleanup_for_each_child(&self, _parent_run_id: &str, child_run_id: &str) {
        self.cleaned_up
            .lock()
            .unwrap()
            .push(child_run_id.to_owned());
    }
}

#[tokio::test]
async fn parallel_for_each_flows_counts_targets_merges_in_order_and_reports_merge_conflict_with_completed_child(
) {
    let find_step = plain_directive("find", 1, Some(true));
    let part_step = plain_directive("work", 1, None);

    let brain = ScriptedBrain::start_with(move |path, body| {
        if path == "/v1/workflows/start" {
            return json!({
                "protocol_version": "v2",
                "run_id": "run-parent-e11",
                "pack_version": "sample@1.0.0",
                "workflow_version": "1.0.0",
                "run_token": "tok-parent-0",
                "directive": find_step,
                "delivers_changes": true
            });
        }
        let tok = body["run_token"].as_str().unwrap_or("");
        match tok {
            "tok-parent-0" => {
                // Spawn 3 children in reverse order (`target-2`, `target-0`, `target-1`) to
                // prove Desktop sorts and merges strictly in ascending target order.
                json!({
                    "protocol_version": "v2",
                    "run_token": "tok-parent-1",
                    "decision": {
                        "kind": "spawn_sub_workflows",
                        "body": {
                            "step_seq": 2,
                            "stage_id": "each_part",
                            "await_all": true,
                            "children": [
                                {
                                    "child_run_id": "child-2",
                                    "child_run_token": "tok-child-2-0",
                                    "workflow_id": "sample-part",
                                    "role": "developer",
                                    "depth": 1,
                                    "directive": part_step,
                                    "target": "target-2"
                                },
                                {
                                    "child_run_id": "child-0",
                                    "child_run_token": "tok-child-0-0",
                                    "workflow_id": "sample-part",
                                    "role": "developer",
                                    "depth": 1,
                                    "directive": part_step,
                                    "target": "target-0"
                                },
                                {
                                    "child_run_id": "child-1",
                                    "child_run_token": "tok-child-1-0",
                                    "workflow_id": "sample-part",
                                    "role": "developer",
                                    "depth": 1,
                                    "directive": part_step,
                                    "target": "target-1"
                                }
                            ],
                            "for_each": {
                                "from_stage": "find",
                                "max": 8,
                                "mode": "parallel",
                                "on_error": "continue"
                            }
                        }
                    }
                })
            }
            "tok-child-0-0" => json!({
                "protocol_version": "v2",
                "run_token": "tok-child-0-proof",
                "decision": {
                    "kind": "complete",
                    "body": {"run_id": "child-0", "steps_executed": 1, "receipt_chain_hash": "0".repeat(64)}
                }
            }),
            "tok-child-1-0" => json!({
                "protocol_version": "v2",
                "run_token": "tok-child-1-proof",
                "decision": {
                    "kind": "complete",
                    "body": {"run_id": "child-1", "steps_executed": 1, "receipt_chain_hash": "1".repeat(64)}
                }
            }),
            "tok-child-2-0" => json!({
                "protocol_version": "v2",
                "run_token": "tok-child-2-proof",
                "decision": {
                    "kind": "complete",
                    "body": {"run_id": "child-2", "steps_executed": 1, "receipt_chain_hash": "2".repeat(64)}
                }
            }),
            "tok-parent-1" => json!({
                "protocol_version": "v2",
                "run_token": "tok-parent-final",
                "decision": {
                    "kind": "complete",
                    "body": {"run_id": "run-parent-e11", "steps_executed": 2, "receipt_chain_hash": "f".repeat(64)}
                }
            }),
            other => panic!("unexpected run_token `{other}`"),
        }
    })
    .await;

    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let (_dir, client) = new_client(&brain.url, store.clone());
    let merge_order = Arc::new(Mutex::new(Vec::new()));
    let cleaned_up = Arc::new(Mutex::new(Vec::new()));
    let executed_runs = Arc::new(Mutex::new(Vec::new()));
    let exec = Arc::new(ForEachFlowsMockExec {
        targets: vec!["alpha".into(), "beta".into(), "gamma".into()],
        conflict_targets: vec!["target-1".into()],
        merge_order: merge_order.clone(),
        cleaned_up: cleaned_up.clone(),
        executed_runs: executed_runs.clone(),
    });
    let driver = RemoteRunDriver::new(client, store, exec, CancellationToken::new()).with_retry(
        RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        },
    );
    let (started, _) = driver.start(&start_request("req-e11-1")).await.unwrap();
    let outcome = driver
        .drive(started.run_id, started.run_token, started.directive, 0)
        .await;
    assert!(matches!(outcome, RunOutcome::Completed { .. }));

    // Capability `for_each_flows` advertised.
    assert!(capabilities_for(Some(PROTOCOL_VERSION_V2))
        .unwrap()
        .iter()
        .any(|c| c == CAPABILITY_FOR_EACH_FLOWS));
    assert!(HEADER_CLIENT_CAPABILITIES.contains(CAPABILITY_FOR_EACH_FLOWS));

    // Merges happened strictly in ascending target order: target-0, target-1, target-2.
    assert_eq!(
        *merge_order.lock().unwrap(),
        vec!["target-0", "target-1", "target-2"]
    );

    let reqs = brain.take_requests();
    let find_receipt = reqs
        .iter()
        .find(|(p, b)| p == "/v1/workflows/next-step" && b["stage_id"] == "find")
        .unwrap();
    assert_eq!(find_receipt.1["receipt"]["status"], "succeeded");
    assert_eq!(find_receipt.1["receipt"]["targets"], 3);

    let fan_in = reqs
        .iter()
        .find(|(p, b)| p == "/v1/workflows/next-step" && b["stage_id"] == "each_part")
        .unwrap();
    let r = &fan_in.1["receipt"];
    assert_eq!(r["status"], "failed");
    assert_eq!(
        r["child_summaries"],
        json!([
            {"child_run_id": "child-0", "outcome": "completed", "completion_proof": "tok-child-0-proof"},
            {"child_run_id": "child-1", "outcome": "completed", "completion_proof": "tok-child-1-proof"},
            {"child_run_id": "child-2", "outcome": "completed", "completion_proof": "tok-child-2-proof"}
        ])
    );
    assert_eq!(
        r["items"],
        json!([
            {"id": "target-0", "status": "succeeded"},
            {"id": "target-1", "status": "failed", "reason_code": "merge_conflict"},
            {"id": "target-2", "status": "succeeded"}
        ])
    );
}

#[tokio::test]
async fn sequential_stop_partial_retry_and_ended_child_states_work() {
    let part_step = plain_directive("work", 1, None);
    let brain = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-seq-e11",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-0",
            "directive": plain_directive("prep", 1, None),
            "delivers_changes": false
        }),
        // Partial retry spawn (`target-1` already ended, `target-3` escalates, `target-4` skipped).
        json!({
            "protocol_version": "v2",
            "run_token": "tok-1",
            "decision": {
                "kind": "spawn_sub_workflows",
                "body": {
                    "step_seq": 2,
                    "stage_id": "each_part",
                    "await_all": true,
                    "children": [
                        {
                            "child_run_id": "child-ended-1",
                            "child_run_token": "tok-ended-fallback",
                            "workflow_id": "sample-part",
                            "role": "developer",
                            "depth": 1,
                            "directive": part_step,
                            "target": "target-1"
                        },
                        {
                            "child_run_id": "child-fail-3",
                            "child_run_token": "tok-c3-0",
                            "workflow_id": "sample-part",
                            "role": "developer",
                            "depth": 1,
                            "directive": part_step,
                            "target": "target-3"
                        },
                        {
                            "child_run_id": "child-skip-4",
                            "child_run_token": "tok-c4-0",
                            "workflow_id": "sample-part",
                            "role": "developer",
                            "depth": 1,
                            "directive": part_step,
                            "target": "target-4"
                        }
                    ],
                    "child_states": [
                        {"child_run_id": "child-ended-1", "state": "ended", "target": "target-1"},
                        {"child_run_id": "child-fail-3", "state": "running", "target": "target-3"},
                        {"child_run_id": "child-skip-4", "state": "running", "target": "target-4"}
                    ],
                    "for_each": {
                        "from_stage": "find",
                        "max": 5,
                        "mode": "sequential",
                        "on_error": "stop"
                    }
                }
            }
        }),
        // child-fail-3 escalates
        json!({
            "protocol_version": "v2",
            "run_token": "tok-c3-esc",
            "decision": {
                "kind": "escalate",
                "body": {"stage_id": "work", "reason_code": "failed", "message": "part 3 failed"}
            }
        }),
        // cancel_run for child-skip-4
        json!({
            "protocol_version": "v2",
            "run_token": "tok-c4-cancelled",
            "decision": {
                "kind": "halt",
                "body": {"code": "cancelled", "message": "skipped"}
            }
        }),
        // Parent completes after fan-in
        json!({
            "protocol_version": "v2",
            "run_token": "tok-parent-end",
            "decision": {
                "kind": "complete",
                "body": {"run_id": "run-seq-e11", "steps_executed": 2, "receipt_chain_hash": "d".repeat(64)}
            }
        }),
    ])
    .await;

    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    // Seed `child-ended-1` as already completed in BrainStore (restart scenario).
    store
        .insert_run(&NewRun {
            run_id: "child-ended-1",
            parent_run_id: Some("run-seq-e11"),
            depth: 1,
            workflow_id: "sample-part",
            pack_version: "sample@1.0.0",
            workflow_version: "1.0.0",
            stage_id: "work",
            step_seq: 1,
            run_token: "tok-ended-0",
            delivers_changes: None,
        })
        .unwrap();
    store
        .update_run(
            "child-ended-1",
            &RunUpdate {
                status: Some(status::COMPLETED),
                run_token: Some("tok-ended-proof"),
                ..Default::default()
            },
        )
        .unwrap();

    let (_dir, client) = new_client(&brain.url, store.clone());
    let executed_runs = Arc::new(Mutex::new(Vec::new()));
    let exec = Arc::new(ForEachFlowsMockExec {
        targets: vec![
            "t0".into(),
            "t1".into(),
            "t2".into(),
            "t3".into(),
            "t4".into(),
        ],
        conflict_targets: Vec::new(),
        merge_order: Arc::new(Mutex::new(Vec::new())),
        cleaned_up: Arc::new(Mutex::new(Vec::new())),
        executed_runs: executed_runs.clone(),
    });
    let driver = RemoteRunDriver::new(client, store, exec, CancellationToken::new()).with_retry(
        RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(1),
        },
    );
    let (started, _) = driver.start(&start_request("req-e11-2")).await.unwrap();
    let outcome = driver
        .drive(started.run_id, started.run_token, started.directive, 0)
        .await;
    assert!(matches!(outcome, RunOutcome::Completed { .. }));

    // `child-ended-1` and `child-skip-4` were NEVER executed; only parent `prep` and `child-fail-3` ran.
    assert_eq!(
        *executed_runs.lock().unwrap(),
        vec!["run-seq-e11", "child-fail-3"]
    );

    let reqs = brain.take_requests();
    let fan_in = reqs
        .iter()
        .find(|(p, b)| p == "/v1/workflows/next-step" && b["stage_id"] == "each_part")
        .unwrap();
    let r = &fan_in.1["receipt"];
    assert_eq!(r["status"], "failed");
    assert_eq!(
        r["child_summaries"],
        json!([
            {"child_run_id": "child-ended-1", "outcome": "completed", "completion_proof": "tok-ended-proof"},
            {"child_run_id": "child-fail-3", "outcome": "escalated", "completion_proof": "tok-c3-esc"},
            {"child_run_id": "child-skip-4", "outcome": "halted", "completion_proof": "tok-c4-cancelled"}
        ])
    );
    assert_eq!(
        r["items"],
        json!([
            {"id": "target-1", "status": "succeeded"},
            {"id": "target-3", "status": "failed", "reason_code": "failed"},
            {"id": "target-4", "status": "skipped", "reason_code": "skipped_after_failure"}
        ])
    );
}

#[tokio::test]
async fn outbound_validators_enforce_targets_and_merge_conflict_child_summary_invariants() {
    assert!(validate_outbound_targets(0).is_ok());
    assert!(validate_outbound_targets(MAX_TARGETS).is_ok());
    assert!(validate_outbound_targets(MAX_TARGETS + 1).is_err());

    let completed = ChildRunSummary {
        child_run_id: "c-0".into(),
        outcome: ChildOutcome::Completed,
        completion_proof: "p-0".into(),
        summary_id: None,
    };
    let halted = ChildRunSummary {
        child_run_id: "c-0".into(),
        outcome: ChildOutcome::Halted,
        completion_proof: "p-0".into(),
        summary_id: None,
    };
    let conflict_item = ItemOutcome {
        id: "target-0".into(),
        status: ItemStatus::Failed,
        reason_code: Some("merge_conflict".into()),
    };

    assert!(validate_outbound_for_each_flows(
        std::slice::from_ref(&completed),
        std::slice::from_ref(&conflict_item)
    )
    .is_ok());
    // merge_conflict without child_summaries is rejected.
    assert!(validate_outbound_for_each_flows(&[], std::slice::from_ref(&conflict_item)).is_err());
    // merge_conflict paired with non-completed child is rejected.
    assert!(validate_outbound_for_each_flows(
        std::slice::from_ref(&halted),
        std::slice::from_ref(&conflict_item)
    )
    .is_err());
    // Mismatched lengths rejected.
    assert!(
        validate_outbound_for_each_flows(&[completed.clone(), completed], &[conflict_item])
            .is_err()
    );

    // Client refuses invalid targets before network I/O.
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let (_dir, client) = new_client("http://127.0.0.1:9", store);
    let err = client
        .next_step(&NextStepRequest {
            run_token: "tok".into(),
            step_seq: 1,
            stage_id: "find".into(),
            receipt: StepReceipt {
                status: ReceiptStatus::Succeeded,
                documents: Vec::new(),
                tests_passed: None,
                lint_passed: None,
                review_approved: None,
                changed: None,
                notes: None,
                child_summaries: Vec::new(),
                triage: None,
                action_outcome: None,
                action_key: None,
                requirements: None,
                debug: None,
                coding: None,
                review_issues: None,
                filed_issue: None,
                executed_role: None,
                acceptance: None,
                result: None,
                report: BTreeMap::new(),
                hashes: BTreeMap::new(),
                items: None,
                calls: None,
                reason_code: None,
                votes: None,
                targets: Some(MAX_TARGETS + 1),
            },
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        tamma_brain_client::BrainClientError::Invalid(_)
    ));
}
