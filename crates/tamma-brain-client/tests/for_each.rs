//! Integration & unit tests for Engine 7 `for_each`, `Decision::NotDelivered`,
//! `is_stale_bookmark`, and `for_each` capability advertisement.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_brain_client::client::RemoteWorkflowBrain;
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    parse_for_each_targets, CallOutcome, ExactCallExecutor, ForEachTarget, ForEachTargetSource,
    RemoteRunDriver, RetryPolicy, StepContext,
};
use tamma_brain_client::error::BrainClientError;
use tamma_brain_client::protocol::{
    capabilities_for, ErrorCode, ExactCall, ForEachMode, ForEachOnError, ForEachSpec, IssueContext,
    ItemOutcome, ItemStatus, ModelTier, Role, StartRunRequest, StepDirective, CAPABILITY_FOR_EACH,
    PROTOCOL_VERSION_V2,
};
use tamma_brain_client::store::BrainStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn make_directive(stage_id: &str, step_seq: u32, for_each: Option<ForEachSpec>) -> StepDirective {
    StepDirective {
        step_id: format!("step-{step_seq}"),
        step_seq,
        stage_id: stage_id.into(),
        pack_version: "sample@1.0.0".into(),
        workflow_version: "1.0.0".into(),
        role: Role::Implementer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("Run sample stage {stage_id}."),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role: Role::Implementer,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(2),
            timeout_ms: None,
            skill: None,
        }],
        max_retries: 0,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-for-each".into(),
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
        for_each,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    }
}

/// Minimal scripted loopback HTTP/1.1 Brain server for inspecting exact outbound JSON requests.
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
                                "run_id": "run-fe",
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

fn new_driver(
    url: &str,
    exec: Arc<dyn ExactCallExecutor>,
) -> (tempfile::TempDir, RemoteRunDriver, Arc<BrainStore>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(BrainStore::open(&dir.path().join("brain.sqlite")).unwrap());
    store.accept_workflow_consent().unwrap();
    let device = Arc::new(DeviceIdentity::ephemeral().unwrap());
    let http = reqwest::Client::builder().build().unwrap();
    let brain = RemoteWorkflowBrain::new(
        http,
        url.to_owned(),
        device,
        Some(zeroize::Zeroizing::new("h.e30.s".to_owned())),
        store.clone(),
    );
    let driver = RemoteRunDriver::new(brain, store.clone(), exec, CancellationToken::new())
        .with_retry(RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(5),
        });
    (dir, driver, store)
}

async fn start_and_drive(
    driver: &RemoteRunDriver,
    req: StartRunRequest,
) -> tamma_brain_client::driver::RunOutcome {
    let (started, _inserted) = driver.start(&req).await.unwrap();
    driver
        .drive(started.run_id, started.run_token, started.directive, 0)
        .await
}

fn v2_start_req(workflow_id: &str) -> StartRunRequest {
    StartRunRequest {
        workflow_id: workflow_id.into(),
        issue: IssueContext {
            title: "Sample issue".into(),
            summary: String::new(),
            labels: Vec::new(),
            language: None,
        },
        client_request_id: Some("req-fe-1".into()),
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        run_context: None,
        capabilities: capabilities_for(Some(PROTOCOL_VERSION_V2)),
        follow_up_of: None,
        client_facts: None,
        inputs: std::collections::BTreeMap::new(),
    }
}

#[test]
fn parse_for_each_targets_supports_json_fences_and_lists() {
    assert_eq!(
        parse_for_each_targets(r#"{"targets": ["alpha", "beta", "gamma"]}"#),
        vec!["alpha", "beta", "gamma"]
    );
    assert_eq!(
        parse_for_each_targets("Here is the list:\n```json\n{\"items\": [\"one\", \"two\"]}\n```"),
        vec!["one", "two"]
    );
    assert_eq!(parse_for_each_targets(r#"["a", "b"]"#), vec!["a", "b"]);
    assert_eq!(
        parse_for_each_targets("- first\n- second\n* third\n4. fourth\n"),
        vec!["first", "second", "third", "fourth"]
    );
    assert!(parse_for_each_targets(r#"{"targets": []}"#).is_empty());
    assert!(parse_for_each_targets("   \n  ").is_empty());
}

#[test]
fn capabilities_and_item_outcome_invariants_hold() {
    let caps = capabilities_for(Some(PROTOCOL_VERSION_V2)).expect("v2 capabilities");
    assert!(
        caps.iter().any(|c| c == CAPABILITY_FOR_EACH),
        "v2 start body must declare for_each capability: {caps:?}"
    );
    assert!(capabilities_for(None).is_none());

    // `succeeded` must never carry `reason_code`.
    let ok = ItemOutcome::with_reason(0, ItemStatus::Succeeded, "ignored");
    assert_eq!(ok.id, "target-0");
    assert_eq!(ok.status, ItemStatus::Succeeded);
    assert_eq!(ok.reason_code, None);

    // Unknown-class reasons ALWAYS map to `ItemStatus::Unknown`, whatever status was passed.
    for reason in [
        "cancelled",
        "interrupted",
        "timed_out",
        "unreachable",
        "unknown_state",
    ] {
        let item = ItemOutcome::with_reason(2, ItemStatus::Failed, reason);
        assert_eq!(item.id, "target-2");
        assert_eq!(item.status, ItemStatus::Unknown, "reason={reason}");
        assert_eq!(item.reason_code.as_deref(), Some(reason));
    }

    // `is_stale_bookmark` detects both typed `StaleBookmark` and gateway `conflict: stale_bookmark`.
    let typed = BrainClientError::Api {
        status: 409,
        code: Some(ErrorCode::StaleBookmark),
        message: "stale".into(),
        retry_after_ms: None,
    };
    let conflict_msg = BrainClientError::Api {
        status: 409,
        code: Some(ErrorCode::Conflict),
        message: "conflict: stale_bookmark".into(),
        retry_after_ms: None,
    };
    let other_conflict = BrainClientError::Api {
        status: 409,
        code: Some(ErrorCode::Conflict),
        message: "conflict: other".into(),
        retry_after_ms: None,
    };
    assert!(typed.is_stale_bookmark());
    assert!(conflict_msg.is_stale_bookmark());
    assert!(!other_conflict.is_stale_bookmark());
}

#[tokio::test]
async fn for_each_executes_targets_handles_denial_and_preserves_indices_on_undo() {
    type SeenCall = (String, String, String, Vec<(String, ItemOutcome)>);
    struct TargetExec {
        source: Mutex<ForEachTargetSource>,
        seen: Mutex<Vec<SeenCall>>,
    }
    impl ExactCallExecutor for TargetExec {
        fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            self.seen.lock().unwrap().push((
                ctx.directive.stage_id.clone(),
                "single".into(),
                String::new(),
                Vec::new(),
            ));
            CallOutcome::default()
        }

        fn for_each_targets(&self, _run_id: &str, from_stage: &str) -> ForEachTargetSource {
            if from_stage == "find" {
                self.source.lock().unwrap().clone()
            } else {
                // Simulate real `DaemonExecutor` behavior: `apply` persisted its last provider
                // turn's free-form output under stage id `apply`, which parses as non-matching
                // prose/list instead of `find`'s original target list.
                ForEachTargetSource::Targets(vec!["Provider turn summary for apply".into()])
            }
        }

        fn execute_for_target(
            &self,
            ctx: &StepContext<'_>,
            _call: &ExactCall,
            target: &ForEachTarget<'_>,
        ) -> CallOutcome {
            self.seen.lock().unwrap().push((
                ctx.directive.stage_id.clone(),
                target.id.to_owned(),
                target.value.to_owned(),
                target.prior_outcomes.to_vec(),
            ));
            // On forward stage `apply`, target-0 succeeds and target-1 is denied governance approval.
            if ctx.directive.stage_id == "apply" && target.index == 1 {
                return CallOutcome::blocked("governance.denied");
            }
            CallOutcome::default()
        }
    }

    let spec_find = ForEachSpec {
        from_stage: "find".into(),
        max: 5,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    };
    let spec_from_apply = ForEachSpec {
        from_stage: "apply".into(),
        max: 5,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    };
    let find_dir = make_directive("find", 1, None);
    let apply_dir = make_directive("apply", 2, Some(spec_find));
    // Arbitrary stage name (`restore`, no `"undo"`/`"rollback"`/`"revert"` in name) referencing
    // the earlier `for_each` stage itself (`from_stage: "apply"`).
    let restore_dir = make_directive("restore", 3, Some(spec_from_apply));

    let brain = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-fe-undo",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": find_dir
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": { "kind": "execute", "body": apply_dir }
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-3",
            "decision": { "kind": "execute", "body": restore_dir }
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-4",
            "decision": {
                "kind": "not_delivered",
                "body": { "reason_code": "undo_failed" }
            }
        }),
    ])
    .await;

    let exec = Arc::new(TargetExec {
        source: Mutex::new(ForEachTargetSource::Targets(vec![
            "svc-a".into(),
            "svc-b".into(),
            "svc-c".into(),
        ])),
        seen: Mutex::new(Vec::new()),
    });
    let (_dir, driver, store) = new_driver(&brain.url, exec.clone());
    let outcome = start_and_drive(&driver, v2_start_req("sample-fe")).await;
    assert_eq!(outcome.status(), "completed");

    let reqs = brain.take_requests();
    assert_eq!(reqs.len(), 4);
    // Start request declares `"for_each"` in JSON body `capabilities`.
    let start_caps = reqs[0].1["capabilities"].as_array().unwrap();
    assert!(start_caps.iter().any(|c| c == CAPABILITY_FOR_EACH));

    // Step 1 (`find`, non-for_each) MUST omit `items` so the cell never returns `unexpected_items`.
    assert!(
        reqs[1].1["receipt"].get("items").is_none(),
        "non-for_each receipt must omit items: {}",
        reqs[1].1
    );

    // Step 2 (`apply`, for_each): target-0 succeeded, target-1 blocked (governance_denied),
    // target-2 skipped (skipped_after_failure). Overall status MUST be `failed` because target-0
    // already changed, ensuring the cell runs undo.
    let apply_receipt = &reqs[2].1["receipt"];
    assert_eq!(apply_receipt["status"], "failed", "{apply_receipt}");
    assert_eq!(
        apply_receipt["items"],
        json!([
            {"id": "target-0", "status": "succeeded"},
            {"id": "target-1", "status": "failed", "reason_code": "governance_denied"},
            {"id": "target-2", "status": "skipped", "reason_code": "skipped_after_failure"}
        ])
    );

    // Step 3 (`restore`, arbitrary stage name, `from_stage: "apply"`): runs every target in order
    // without guessing from stage names, passing each target's exact recorded prior outcomes locally,
    // and reports the full target-0..2 list.
    let undo_receipt = &reqs[3].1["receipt"];
    assert_eq!(undo_receipt["status"], "succeeded", "{undo_receipt}");
    assert_eq!(
        undo_receipt["items"],
        json!([
            {"id": "target-0", "status": "succeeded"},
            {"id": "target-1", "status": "succeeded"},
            {"id": "target-2", "status": "succeeded"}
        ])
    );

    let seen = exec.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 6);
    assert_eq!(seen[0].0, "find");
    assert_eq!(
        (seen[1].0.as_str(), seen[1].1.as_str(), seen[1].2.as_str()),
        ("apply", "target-0", "svc-a")
    );
    assert!(seen[1].3.is_empty());
    assert_eq!(
        (seen[2].0.as_str(), seen[2].1.as_str(), seen[2].2.as_str()),
        ("apply", "target-1", "svc-b")
    );
    assert_eq!(
        (seen[3].0.as_str(), seen[3].1.as_str(), seen[3].2.as_str()),
        ("restore", "target-0", "svc-a")
    );
    assert_eq!(seen[3].3, vec![("apply".into(), ItemOutcome::succeeded(0))]);
    assert_eq!(
        (seen[4].0.as_str(), seen[4].1.as_str(), seen[4].2.as_str()),
        ("restore", "target-1", "svc-b")
    );
    assert_eq!(
        seen[4].3,
        vec![(
            "apply".into(),
            ItemOutcome::with_reason(1, ItemStatus::Failed, "governance_denied")
        )]
    );
    assert_eq!(
        (seen[5].0.as_str(), seen[5].1.as_str(), seen[5].2.as_str()),
        ("restore", "target-2", "svc-c")
    );
    assert_eq!(
        seen[5].3,
        vec![(
            "apply".into(),
            ItemOutcome::with_reason(2, ItemStatus::Skipped, "skipped_after_failure")
        )]
    );

    // `Decision::NotDelivered` with `reason_code: "undo_failed"` records the plain-language message.
    let row = store.run("run-fe-undo").unwrap().unwrap();
    assert_eq!(row.escalation_code.as_deref(), Some("undo_failed"));
    assert_eq!(
        row.escalation_message.as_deref(),
        Some("It failed, and the undo failed too.")
    );
}

#[tokio::test]
async fn for_each_empty_list_sends_explicit_empty_items_and_error_cases_fail_closed() {
    struct SourceExec {
        source: ForEachTargetSource,
        ran: Mutex<usize>,
    }
    impl ExactCallExecutor for SourceExec {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            *self.ran.lock().unwrap() += 1;
            CallOutcome::default()
        }
        fn for_each_targets(&self, _run_id: &str, _from_stage: &str) -> ForEachTargetSource {
            self.source.clone()
        }
    }

    let spec = ForEachSpec {
        from_stage: "find".into(),
        max: 2,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    };

    // Case 1: Empty target list -> `"items": []` (NEVER omitted!), status `failed`, 0 calls run.
    let d1 = make_directive("tidy", 1, Some(spec.clone()));
    let b1 = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-empty",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": d1
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": { "kind": "not_delivered" }
        }),
    ])
    .await;
    let e1 = Arc::new(SourceExec {
        source: ForEachTargetSource::Targets(Vec::new()),
        ran: Mutex::new(0),
    });
    let (_tmp1, drv1, _st1) = new_driver(&b1.url, e1.clone());
    start_and_drive(&drv1, v2_start_req("sample-empty")).await;
    assert_eq!(*e1.ran.lock().unwrap(), 0);
    let r1 = &b1.take_requests()[1].1["receipt"];
    assert_eq!(r1["status"], "failed", "{r1}");
    assert_eq!(
        r1["items"],
        json!([]),
        "empty target list must send items: []"
    );

    // Case 2: Too many targets (> max=2) -> `too_many_items`, 0 calls run.
    let d2 = make_directive("tidy", 1, Some(spec.clone()));
    let b2 = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_id": "run-many",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-1",
        "directive": d2
    })])
    .await;
    let e2 = Arc::new(SourceExec {
        source: ForEachTargetSource::Targets(vec!["a".into(), "b".into(), "c".into()]),
        ran: Mutex::new(0),
    });
    let (_tmp2, drv2, _st2) = new_driver(&b2.url, e2.clone());
    start_and_drive(&drv2, v2_start_req("sample-many")).await;
    assert_eq!(*e2.ran.lock().unwrap(), 0);
    let r2 = &b2.take_requests()[1].1["receipt"];
    assert_eq!(r2["status"], "failed");
    assert_eq!(
        r2["items"],
        json!([{"id": "target-0", "status": "failed", "reason_code": "too_many_items"}])
    );

    // Case 3: Missing stage output -> `missing_stage_output`, 0 calls run.
    let d3 = make_directive("tidy", 1, Some(spec.clone()));
    let b3 = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_id": "run-missing",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-1",
        "directive": d3
    })])
    .await;
    let e3 = Arc::new(SourceExec {
        source: ForEachTargetSource::Missing,
        ran: Mutex::new(0),
    });
    let (_tmp3, drv3, _st3) = new_driver(&b3.url, e3.clone());
    start_and_drive(&drv3, v2_start_req("sample-missing")).await;
    assert_eq!(*e3.ran.lock().unwrap(), 0);
    let r3 = &b3.take_requests()[1].1["receipt"];
    assert_eq!(
        r3["items"],
        json!([{"id": "target-0", "status": "failed", "reason_code": "missing_stage_output"}])
    );

    // Case 4: Truncated stage output -> `truncated_stage_output` (`unknown`), 0 calls run.
    let d4 = make_directive("tidy", 1, Some(spec));
    let b4 = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_id": "run-trunc",
        "pack_version": "sample@1.0.0",
        "workflow_version": "1.0.0",
        "run_token": "tok-1",
        "directive": d4
    })])
    .await;
    let e4 = Arc::new(SourceExec {
        source: ForEachTargetSource::Truncated,
        ran: Mutex::new(0),
    });
    let (_tmp4, drv4, _st4) = new_driver(&b4.url, e4.clone());
    start_and_drive(&drv4, v2_start_req("sample-trunc")).await;
    assert_eq!(*e4.ran.lock().unwrap(), 0);
    let r4 = &b4.take_requests()[1].1["receipt"];
    assert_eq!(
        r4["items"],
        json!([{"id": "target-0", "status": "unknown", "reason_code": "truncated_stage_output"}])
    );
}

#[tokio::test]
async fn for_each_rejects_reordered_empty_or_oversized_target_list_mutation_with_plan_changed() {
    struct MutatingExec {
        calls: Mutex<VecDeque<ForEachTargetSource>>,
        ran: Mutex<usize>,
    }
    impl ExactCallExecutor for MutatingExec {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            *self.ran.lock().unwrap() += 1;
            CallOutcome::default()
        }
        fn for_each_targets(&self, _run_id: &str, _from_stage: &str) -> ForEachTargetSource {
            self.calls
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(ForEachTargetSource::Missing)
        }
    }

    let spec = ForEachSpec {
        from_stage: "find".into(),
        max: 2,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    };

    for (case_name, mutated) in [
        (
            "reordered equal length",
            ForEachTargetSource::Targets(vec!["svc-b".into(), "svc-a".into()]),
        ),
        (
            "replaced equal length",
            ForEachTargetSource::Targets(vec!["svc-a".into(), "svc-z".into()]),
        ),
        ("became empty", ForEachTargetSource::Targets(Vec::new())),
        (
            "became oversized",
            ForEachTargetSource::Targets(vec!["svc-a".into(), "svc-b".into(), "svc-c".into()]),
        ),
    ] {
        let d1 = make_directive("apply", 1, Some(spec.clone()));
        let d2 = make_directive("restore", 2, Some(spec.clone()));
        let brain = ScriptedBrain::start(vec![
            json!({
                "protocol_version": "v2",
                "run_id": "run-mut",
                "pack_version": "sample@1.0.0",
                "workflow_version": "1.0.0",
                "run_token": "tok-1",
                "directive": d1
            }),
            json!({
                "protocol_version": "v2",
                "run_token": "tok-2",
                "decision": { "kind": "execute", "body": d2 }
            }),
        ])
        .await;
        let exec = Arc::new(MutatingExec {
            calls: Mutex::new(VecDeque::from([
                ForEachTargetSource::Targets(vec!["svc-a".into(), "svc-b".into()]),
                mutated,
            ])),
            ran: Mutex::new(0),
        });
        let (_tmp, driver, _store) = new_driver(&brain.url, exec.clone());
        start_and_drive(&driver, v2_start_req("sample-mut")).await;
        assert_eq!(
            *exec.ran.lock().unwrap(),
            2,
            "{case_name}: second stage must not run any mutated target"
        );
        let r2 = &brain.take_requests()[2].1["receipt"];
        assert_eq!(r2["status"], "failed", "{case_name}: {r2}");
        assert_eq!(
            r2["items"],
            json!([
                {"id": "target-0", "status": "failed", "reason_code": "plan_changed"},
                {"id": "target-1", "status": "failed", "reason_code": "plan_changed"}
            ]),
            "{case_name}"
        );
    }
}

#[tokio::test]
async fn structured_binds_blocks_approval_before_respond_and_allows_rejection() {
    use tamma_brain_client::driver::{HumanAnswer, HumanWaits, WaitPlanEvidence};
    use tamma_brain_client::protocol::{
        AnsweredBy, AwaitHumanDirective, HumanWaitKind, WaitBinds, WaitOption,
    };

    struct InvalidBindExec;
    impl ExactCallExecutor for InvalidBindExec {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            CallOutcome::default()
        }
        fn wait_plan_evidence(
            &self,
            _run_id: &str,
            _wait: &AwaitHumanDirective,
        ) -> Option<WaitPlanEvidence> {
            Some(WaitPlanEvidence {
                stage_id: "draft".into(),
                body: String::new(),
                sha256: String::new(),
                truncated: false,
                invalid: true,
            })
        }
    }

    let d1 = make_directive("draft", 1, None);
    let bound_wait = AwaitHumanDirective {
        wait_id: "w-struct".into(),
        step_seq: 2,
        stage_id: "confirm".into(),
        kind: HumanWaitKind::PlanDecision,
        reason_code: None,
        question: "Go ahead with the draft?".into(),
        options: vec![
            WaitOption {
                id: "yes".into(),
                label: "Go ahead".into(),
                orchestrator: false,
            },
            WaitOption {
                id: "edit".into(),
                label: "Change it".into(),
                orchestrator: false,
            },
        ],
        action_key: None,
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        binds: Some(WaitBinds::Structured {
            name: "draft".into(),
            sha256: "a".repeat(64),
        }),
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: None,
    };

    let brain = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-struct-gate",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": d1
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": { "kind": "await_human", "body": bound_wait }
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-3",
            "decision": { "kind": "not_delivered" }
        }),
    ])
    .await;

    let waits = HumanWaits::default();
    let (_tmp, driver, _store) = new_driver(&brain.url, Arc::new(InvalidBindExec));
    let driver = driver.with_human_waits(waits.clone());

    let drive_task =
        tokio::spawn(
            async move { start_and_drive(&driver, v2_start_req("sample-struct-bind")).await },
        );

    // Wait for the bound wait to register.
    for _ in 0..50 {
        if !waits.all().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(waits.all().len(), 1);
    assert!(waits.all()[0].is_structured_bind_unapprovable());

    // Approval choice MUST be rejected locally BEFORE `/respond` ever hits Brain.
    let err = waits
        .answer(
            "run-struct-gate",
            HumanAnswer {
                wait_id: "w-struct".into(),
                choice: "yes".into(),
                answer: None,
                answered_by: AnsweredBy::User,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, BrainClientError::Invalid(_)), "{err:?}");
    assert_eq!(
        waits.all().len(),
        1,
        "wait must stay open after local approval refusal"
    );
    assert!(
        !brain
            .take_requests()
            .iter()
            .any(|(path, _)| path == "/v1/workflows/respond"),
        "invalid bound approval must never reach /respond"
    );

    // Rejection/edit choice MUST still be permitted and reach Brain.
    waits
        .answer(
            "run-struct-gate",
            HumanAnswer {
                wait_id: "w-struct".into(),
                choice: "edit".into(),
                answer: None,
                answered_by: AnsweredBy::User,
            },
        )
        .await
        .unwrap();
    let outcome = drive_task.await.unwrap();
    assert_eq!(outcome.status(), "completed");
    let respond_req = brain
        .take_requests()
        .into_iter()
        .find(|(path, _)| path == "/v1/workflows/respond")
        .expect("rejection reaches /respond");
    assert_eq!(respond_req.1["choice"], "edit");
}

#[tokio::test]
async fn outbound_next_step_enforces_for_each_item_invariants() {
    use tamma_brain_client::protocol::{NextStepRequest, ReceiptStatus, StepReceipt};

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(BrainStore::open(&dir.path().join("brain.sqlite")).unwrap());
    store.accept_workflow_consent().unwrap();
    let device = Arc::new(DeviceIdentity::ephemeral().unwrap());
    let http = reqwest::Client::builder().build().unwrap();
    // Unused address: validation must reject BEFORE opening any connection.
    let brain = RemoteWorkflowBrain::new(
        http,
        "http://127.0.0.1:1".to_owned(),
        device,
        Some(zeroize::Zeroizing::new("h.e30.s".to_owned())),
        store,
    );

    let send = |items: Vec<ItemOutcome>| {
        let mut receipt: StepReceipt = serde_json::from_value(json!({"status": "failed"})).unwrap();
        receipt.items = Some(items);
        let req = NextStepRequest {
            run_token: "tok".into(),
            step_seq: 1,
            stage_id: "tidy".into(),
            receipt,
        };
        let brain = brain.clone();
        async move { brain.next_step(&req).await }
    };

    let bad_cases = vec![
        // Succeeded with reason_code
        vec![ItemOutcome {
            id: "target-0".into(),
            status: ItemStatus::Succeeded,
            reason_code: Some("failed".into()),
        }],
        // Failed without reason_code
        vec![ItemOutcome {
            id: "target-0".into(),
            status: ItemStatus::Failed,
            reason_code: None,
        }],
        // Unknown-class reason with wrong status (`failed` instead of `unknown`)
        vec![ItemOutcome {
            id: "target-0".into(),
            status: ItemStatus::Failed,
            reason_code: Some("cancelled".into()),
        }],
        // Gap in sequential IDs
        vec![ItemOutcome::succeeded(0), ItemOutcome::succeeded(2)],
        // Duplicate IDs
        vec![ItemOutcome::succeeded(0), ItemOutcome::succeeded(0)],
        // Leading zero ID
        vec![ItemOutcome {
            id: "target-00".into(),
            status: ItemStatus::Succeeded,
            reason_code: None,
        }],
        // Free-text reason_code
        vec![ItemOutcome {
            id: "target-0".into(),
            status: ItemStatus::Failed,
            reason_code: Some("arbitrary user text".into()),
        }],
    ];

    for (idx, bad) in bad_cases.into_iter().enumerate() {
        let err = send(bad).await.unwrap_err();
        assert!(
            matches!(err, BrainClientError::Invalid(_)),
            "case #{idx} must fail validation before network: {err:?}"
        );
    }

    // Sanity check: valid receipt passes outbound validator (reaches transport/connect error).
    let mut ok_receipt: StepReceipt =
        serde_json::from_value(json!({"status": "succeeded"})).unwrap();
    ok_receipt.status = ReceiptStatus::Succeeded;
    ok_receipt.items = Some(vec![ItemOutcome::succeeded(0)]);
    let res = brain
        .next_step(&NextStepRequest {
            run_token: "tok".into(),
            step_seq: 1,
            stage_id: "tidy".into(),
            receipt: ok_receipt,
        })
        .await;
    assert!(
        matches!(res, Err(BrainClientError::Transport(_))),
        "valid items must pass local validator: {res:?}"
    );
}

/// A run resumed between two chained `for_each` stages (the second's `from_stage` is the
/// first) checks the second against the list the first ran on, with each target's recorded
/// outcomes, exactly as without the restart: the history is kept with the run, never rebuilt
/// from the first stage's own output.
#[tokio::test]
async fn a_run_resumed_between_chained_for_each_stages_uses_the_list_the_first_ran_on() {
    type SeenCall = (String, String, Vec<(String, ItemOutcome)>);
    struct TargetExec {
        seen: Mutex<Vec<SeenCall>>,
    }
    impl ExactCallExecutor for TargetExec {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            CallOutcome::default()
        }
        fn for_each_targets(&self, _run_id: &str, from_stage: &str) -> ForEachTargetSource {
            if from_stage == "find" {
                ForEachTargetSource::Targets(vec!["svc-a".into(), "svc-b".into()])
            } else {
                // What `apply` itself left as its output: never a target list.
                ForEachTargetSource::Targets(vec!["Provider turn summary for apply".into()])
            }
        }
        fn execute_for_target(
            &self,
            ctx: &StepContext<'_>,
            _call: &ExactCall,
            target: &ForEachTarget<'_>,
        ) -> CallOutcome {
            self.seen.lock().unwrap().push((
                ctx.directive.stage_id.clone(),
                target.value.to_owned(),
                target.prior_outcomes.to_vec(),
            ));
            CallOutcome::default()
        }
    }
    let spec = |from: &str| ForEachSpec {
        from_stage: from.into(),
        max: 5,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    };
    let find_dir = make_directive("find", 1, None);
    let apply_dir = make_directive("apply", 2, Some(spec("find")));
    let restore_dir = make_directive("restore", 3, Some(spec("apply")));

    // Before the restart: `find`, then `apply` over its list.
    let before = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-fe-resume",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": find_dir
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": { "kind": "execute", "body": apply_dir }
        }),
    ])
    .await;
    let exec = Arc::new(TargetExec {
        seen: Mutex::new(Vec::new()),
    });
    let (dir, driver, store) = new_driver(&before.url, exec.clone());
    let _ = start_and_drive(&driver, v2_start_req("sample-fe")).await;
    drop(driver);
    drop(store);
    assert_eq!(
        before.take_requests()[2].1["receipt"]["items"],
        json!([{"id": "target-0", "status": "succeeded"}, {"id": "target-1", "status": "succeeded"}])
    );

    // After it: a new driver on the same store, nothing in memory, picks the run up at
    // `restore`.
    let after = ScriptedBrain::start(vec![json!({
        "protocol_version": "v2",
        "run_token": "tok-4",
        "decision": {
            "kind": "not_delivered",
            "body": { "reason_code": "undo_failed" }
        }
    })])
    .await;
    let store = Arc::new(BrainStore::open(&dir.path().join("brain.sqlite")).unwrap());
    let brain = RemoteWorkflowBrain::new(
        reqwest::Client::builder().build().unwrap(),
        after.url.clone(),
        Arc::new(DeviceIdentity::ephemeral().unwrap()),
        Some(zeroize::Zeroizing::new("h.e30.s".to_owned())),
        store.clone(),
    );
    let resumed = RemoteRunDriver::new(brain, store, exec.clone(), CancellationToken::new())
        .with_retry(RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(5),
        });
    let _ = resumed
        .drive("run-fe-resume".into(), "tok-3".into(), restore_dir, 0)
        .await;

    let restore_receipt = &after.take_requests()[0].1["receipt"];
    assert_eq!(
        restore_receipt["items"],
        json!([{"id": "target-0", "status": "succeeded"}, {"id": "target-1", "status": "succeeded"}]),
        "{restore_receipt}"
    );
    let seen: Vec<SeenCall> = exec
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(stage, ..)| stage == "restore")
        .cloned()
        .collect();
    assert_eq!(
        seen,
        vec![
            (
                "restore".into(),
                "svc-a".into(),
                vec![("apply".into(), ItemOutcome::succeeded(0))]
            ),
            (
                "restore".into(),
                "svc-b".into(),
                vec![("apply".into(), ItemOutcome::succeeded(1))]
            ),
        ]
    );
}

/// A driver on the store in `dir`, as a restarted Tamma makes it: nothing in memory.
fn driver_on(
    dir: &tempfile::TempDir,
    url: &str,
    exec: Arc<dyn ExactCallExecutor>,
) -> (RemoteRunDriver, Arc<BrainStore>) {
    let store = Arc::new(BrainStore::open(&dir.path().join("brain.sqlite")).unwrap());
    let brain = RemoteWorkflowBrain::new(
        reqwest::Client::builder().build().unwrap(),
        url.to_owned(),
        Arc::new(DeviceIdentity::ephemeral().unwrap()),
        Some(zeroize::Zeroizing::new("h.e30.s".to_owned())),
        store.clone(),
    );
    let driver = RemoteRunDriver::new(brain, store.clone(), exec, CancellationToken::new())
        .with_retry(RetryPolicy {
            attempts: 1,
            base: std::time::Duration::from_millis(1),
            max: std::time::Duration::from_millis(5),
        });
    (driver, store)
}

type SeenTarget = (String, String, Vec<(String, ItemOutcome)>);

/// Records what each target sees; `stop_at` (stage, target) says Tamma is stopping, once.
struct ChainExec {
    seen: Mutex<Vec<SeenTarget>>,
    stop_at: Mutex<Option<(String, String)>>,
}

impl ChainExec {
    fn new(stop_at: Option<(&str, &str)>) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            stop_at: Mutex::new(stop_at.map(|(s, t)| (s.to_owned(), t.to_owned()))),
        })
    }

    fn seen_in(&self, stage: &str) -> Vec<SeenTarget> {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|(s, ..)| s == stage).cloned().collect()
    }
}

impl ExactCallExecutor for ChainExec {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }
    fn for_each_targets(&self, _run_id: &str, from_stage: &str) -> ForEachTargetSource {
        if from_stage == "find" {
            ForEachTargetSource::Targets(vec!["svc-a".into(), "svc-b".into()])
        } else {
            // What a `for_each` stage itself left as its output: never a target list.
            ForEachTargetSource::Targets(vec![format!("Provider turn summary for {from_stage}")])
        }
    }
    fn execute_for_target(
        &self,
        ctx: &StepContext<'_>,
        _call: &ExactCall,
        target: &ForEachTarget<'_>,
    ) -> CallOutcome {
        let stage = ctx.directive.stage_id.clone();
        self.seen.lock().unwrap().push((
            stage.clone(),
            target.value.to_owned(),
            target.prior_outcomes.to_vec(),
        ));
        let mut stop = self.stop_at.lock().unwrap();
        if stop.as_ref() == Some(&(stage, target.value.to_owned())) {
            *stop = None;
            return CallOutcome::failed(tamma_brain_client::STOPPING);
        }
        CallOutcome::default()
    }
}

fn chain_spec(from: &str) -> ForEachSpec {
    ForEachSpec {
        from_stage: from.into(),
        max: 5,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    }
}

/// `find`, then `apply` over its list, as the cell starts a run.
fn find_then_apply() -> Vec<Value> {
    vec![
        json!({
            "protocol_version": "v2",
            "run_id": "run-fe-chain",
            "pack_version": "sample@1.0.0",
            "workflow_version": "1.0.0",
            "run_token": "tok-1",
            "directive": make_directive("find", 1, None)
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-2",
            "decision": {
                "kind": "execute",
                "body": make_directive("apply", 2, Some(chain_spec("find")))
            }
        }),
    ]
}

#[tokio::test]
async fn a_for_each_stage_stopped_inside_and_run_again_replaces_what_it_recorded() {
    // Before the restart: `apply` stops inside its second target.
    let before = ScriptedBrain::start(find_then_apply()).await;
    let exec = ChainExec::new(Some(("apply", "svc-b")));
    let (dir, driver, store) = new_driver(&before.url, exec.clone());
    let outcome = start_and_drive(&driver, v2_start_req("sample-fe")).await;
    assert!(
        matches!(outcome, tamma_brain_client::driver::RunOutcome::Interrupted),
        "{outcome:?}"
    );
    assert_eq!(before.take_requests().len(), 2, "apply sent no receipt");
    drop(driver);
    drop(store);

    // After it: the cell runs `apply` again, then `restore` over it.
    let after = ScriptedBrain::start(vec![
        json!({
            "protocol_version": "v2",
            "run_token": "tok-4",
            "decision": {
                "kind": "execute",
                "body": make_directive("restore", 3, Some(chain_spec("apply")))
            }
        }),
        json!({
            "protocol_version": "v2",
            "run_token": "tok-5",
            "decision": {
                "kind": "not_delivered",
                "body": { "reason_code": "undo_failed" }
            }
        }),
    ])
    .await;
    let (resumed, _store) = driver_on(&dir, &after.url, exec.clone());
    let _ = resumed
        .drive(
            "run-fe-chain".into(),
            "tok-3".into(),
            make_directive("apply", 2, Some(chain_spec("find"))),
            0,
        )
        .await;
    let requests = after.take_requests();
    assert_eq!(
        requests[0].1["receipt"]["items"],
        json!([{"id": "target-0", "status": "succeeded"}, {"id": "target-1", "status": "succeeded"}]),
        "{requests:?}"
    );

    // `apply`'s targets, the first time and again, never see what `apply` recorded.
    let applied = exec.seen_in("apply");
    assert_eq!(applied.len(), 4, "{applied:?}");
    for (_, target, prior) in &applied {
        assert!(prior.is_empty(), "{target} saw {prior:?}");
    }
    // `restore` sees one `apply` entry per target: the rerun's.
    assert_eq!(
        exec.seen_in("restore"),
        vec![
            (
                "restore".into(),
                "svc-a".into(),
                vec![("apply".into(), ItemOutcome::succeeded(0))]
            ),
            (
                "restore".into(),
                "svc-b".into(),
                vec![("apply".into(), ItemOutcome::succeeded(1))]
            ),
        ]
    );
}

#[tokio::test]
async fn a_run_whose_kept_lists_cannot_be_read_fails_with_its_code_before_any_step() {
    let before = ScriptedBrain::start(find_then_apply()).await;
    let exec = ChainExec::new(Some(("apply", "svc-a")));
    let (dir, driver, store) = new_driver(&before.url, exec.clone());
    let _ = start_and_drive(&driver, v2_start_req("sample-fe")).await;
    drop(driver);
    store
        .set_for_each_history("run-fe-chain", &"not a map")
        .unwrap();
    drop(store);
    let seen = exec.seen.lock().unwrap().len();

    let after = ScriptedBrain::start(Vec::new()).await;
    let (resumed, store) = driver_on(&dir, &after.url, exec.clone());
    let outcome = resumed
        .drive(
            "run-fe-chain".into(),
            "tok-3".into(),
            make_directive("apply", 2, Some(chain_spec("find"))),
            0,
        )
        .await;
    assert!(
        matches!(&outcome, tamma_brain_client::driver::RunOutcome::Failed { code } if code == "BRAIN.LOCAL_STATE"),
        "{outcome:?}"
    );
    let row = store.run("run-fe-chain").unwrap().unwrap();
    assert_eq!(row.status, "failed");
    assert_eq!(row.last_error_code.as_deref(), Some("BRAIN.LOCAL_STATE"));
    assert_eq!(exec.seen.lock().unwrap().len(), seen, "no target ran");
    assert!(after.take_requests().is_empty(), "nothing was sent");
}

#[tokio::test]
async fn a_run_started_before_its_lists_were_kept_stops_at_a_chained_stage() {
    // `find` and `apply` ran; the run is from before Tamma kept its lists.
    let before = ScriptedBrain::start(find_then_apply()).await;
    let exec = ChainExec::new(None);
    let (dir, driver, store) = new_driver(&before.url, exec.clone());
    let _ = start_and_drive(&driver, v2_start_req("sample-fe")).await;
    drop(driver);
    drop(store);
    let db = rusqlite::Connection::open(dir.path().join("brain.sqlite")).unwrap();
    db.execute(
        "UPDATE brain_runs SET for_each_history = NULL WHERE run_id = 'run-fe-chain'",
        [],
    )
    .unwrap();
    drop(db);
    let seen = exec.seen.lock().unwrap().len();

    // `restore` over `apply`: nothing says which list `apply` ran on.
    let after = ScriptedBrain::start(Vec::new()).await;
    let (resumed, store) = driver_on(&dir, &after.url, exec.clone());
    let outcome = resumed
        .drive(
            "run-fe-chain".into(),
            "tok-3".into(),
            make_directive("restore", 3, Some(chain_spec("apply"))),
            0,
        )
        .await;
    assert!(
        matches!(&outcome, tamma_brain_client::driver::RunOutcome::Failed { code } if code == "BRAIN.STARTED_BEFORE_UPDATE"),
        "{outcome:?}"
    );
    let row = store.run("run-fe-chain").unwrap().unwrap();
    assert_eq!(row.status, "failed");
    assert_eq!(
        row.last_error_code.as_deref(),
        Some("BRAIN.STARTED_BEFORE_UPDATE")
    );
    assert_eq!(
        exec.seen.lock().unwrap().len(),
        seen,
        "no target ran on a wrong list"
    );
    assert!(
        after.take_requests().is_empty(),
        "no receipt for a wrong list"
    );
}
