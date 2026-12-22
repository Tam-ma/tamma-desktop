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
    struct TargetExec {
        source: Mutex<ForEachTargetSource>,
        seen: Mutex<Vec<(String, String, String)>>,
    }
    impl ExactCallExecutor for TargetExec {
        fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            self.seen.lock().unwrap().push((
                ctx.directive.stage_id.clone(),
                "single".into(),
                String::new(),
            ));
            CallOutcome::default()
        }

        fn for_each_targets(&self, _run_id: &str, _from_stage: &str) -> ForEachTargetSource {
            self.source.lock().unwrap().clone()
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
            ));
            // On forward stage `apply`, target-0 succeeds and target-1 is denied governance approval.
            if ctx.directive.stage_id == "apply" && target.index == 1 {
                return CallOutcome::blocked("governance.denied");
            }
            CallOutcome::default()
        }
    }

    let spec = ForEachSpec {
        from_stage: "find".into(),
        max: 5,
        mode: ForEachMode::Sequential,
        on_error: ForEachOnError::Stop,
    };
    let find_dir = make_directive("find", 1, None);
    let apply_dir = make_directive("apply", 2, Some(spec.clone()));
    let undo_dir = make_directive("undo_apply", 3, Some(spec));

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
            "decision": { "kind": "execute", "body": undo_dir }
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

    // Step 3 (`undo_apply`, for_each): preserves original target-0..2 numbering; ONLY target-0
    // (which changed) ran; untouched target-1 & target-2 are reported as `skipped`.
    let undo_receipt = &reqs[3].1["receipt"];
    assert_eq!(
        undo_receipt["items"],
        json!([
            {"id": "target-0", "status": "succeeded"},
            {"id": "target-1", "status": "skipped", "reason_code": "skipped_after_failure"},
            {"id": "target-2", "status": "skipped", "reason_code": "skipped_after_failure"}
        ])
    );

    let seen = exec.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            ("find".into(), "single".into(), String::new()),
            ("apply".into(), "target-0".into(), "svc-a".into()),
            ("apply".into(), "target-1".into(), "svc-b".into()),
            ("undo_apply".into(), "target-0".into(), "svc-a".into()),
        ]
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
