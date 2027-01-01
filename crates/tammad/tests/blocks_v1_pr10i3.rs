#![allow(clippy::unwrap_used)]

//! Integration tests for `blocks.v1` piece 1 PR 10i3:
//! - Structural `ProviderHub` failure/suspension interpretation & ranked account selection
//! - Late-no "Let it finish" preserving completed AI results without restarting
//! - Message arriving during an in-flight report promoted atomically into an open wish
//! - `SendStoppedReport` bypassing open-card gate and ending cleanly on refusal
//! - Write-once account ownership, account-scoped pending starts, and pre-send ownership checks
//! - Start cards registered locally, open-card gate before `/where`, and `"End the run"` on
//!   blockless refused starts staying ended across sweeps.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_brain_client::blocks_v1::{BlocksV1Client, RunsStartRequest};
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::person_choice_answer;
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_executor::DaemonStepExecutor;
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn open_wf(root: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        root.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap())
}

fn make_single_task_start_resp(run_id: &str, flow: &str, number: u64) -> Value {
    json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": flow,
        "version": "1.0.0",
        "block": format!("b{number}"),
        "number": number,
        "ends_as_done": ["done"],
        "state": {},
        "at_limit": [],
        "parts": {},
        "settings": {},
        "texts": {
            "q1": {
                "question": "Approve step 1?",
                "options": { "approve": "Approve", "rework": "Rework" }
            }
        },
        "app_parts": {},
        "definition": {
            "stage_id": format!("b{number}"),
            "state": {},
            "inside": {
                "stages": [
                    {
                        "kind": "task",
                        "stage_id": "t1",
                        "title": "Step 1",
                        "work": "write",
                        "brief": "Produce step 1",
                        "options": ["done"],
                        "routes": { "done": { "goto": "ask1" } }
                    },
                    {
                        "kind": "ask",
                        "stage_id": "ask1",
                        "who": "person",
                        "title": "Review",
                        "question": "q1",
                        "no": "rework",
                        "options": ["approve", "rework"],
                        "routes": {
                            "approve": { "goto": "t2" },
                            "rework": { "goto": "t1" }
                        }
                    },
                    {
                        "kind": "task",
                        "stage_id": "t2",
                        "title": "Step 2",
                        "work": "write",
                        "brief": "Produce step 2",
                        "options": ["done"],
                        "routes": { "done": { "end": "done" } }
                    }
                ]
            },
            "options": ["done", "stopped"],
            "routes": {
                "done": { "end": "done" },
                "stopped": { "end": "stopped" }
            }
        }
    })
}

type ScriptedHandler = Arc<dyn Fn(&str, &Value) -> (u16, Value) + Send + Sync>;

async fn spawn_scripted_server(handler: ScriptedHandler) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 65536];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let first_line = req_str.lines().next().unwrap_or("");
            let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
            let body_json: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
            let (code, resp_val) = handler(first_line, &body_json);
            let reason = match code {
                200 => "OK",
                400 => "Bad Request",
                409 => "Conflict",
                _ => "Error",
            };
            let resp_body = serde_json::to_string(&resp_val).unwrap();
            let http = format!(
                "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(http.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}")
}

#[test]
fn hub_turn_result_structural_waiting_vs_failure_classification() {
    let opts = vec!["done".to_owned()];

    // Real hub `status: "suspended"` shape with an active `waiting_on` entry -> Waiting.
    let (r, _) = DaemonStepExecutor::interpret_hub_turn_result(
        &json!({
            "status": "suspended",
            "suspension": {
                "reason": "all_candidates_unavailable",
                "detail": "All accounts are cooling down",
                "waiting_on": [{ "instance_id": "acct-1" }]
            }
        }),
        &opts,
        &[],
    );
    assert!(matches!(r, AiStepReply::Waiting { .. }), "got {r:?}");

    // Real hub `status: "failed"` with transient `error.kind` values -> Waiting.
    for kind in [
        "quota_exhausted",
        "rate_limited",
        "auth_expired",
        "unavailable",
    ] {
        let (r, _) = DaemonStepExecutor::interpret_hub_turn_result(
            &json!({
                "status": "failed",
                "error": { "kind": kind, "message": "plain detail" }
            }),
            &opts,
            &[],
        );
        assert!(
            matches!(r, AiStepReply::Waiting { .. }),
            "expected Waiting for kind `{kind}`, got {r:?}"
        );
    }

    // Turn timeout (30 min limit — real Claude/Codex shape: `Unavailable` + `outcome_uncertain`
    // + `reconcile_required: true`) is NOT waiting -> Failed.
    let (r_to, _) = DaemonStepExecutor::interpret_hub_turn_result(
        &json!({
            "status": "failed",
            "reconcile_required": true,
            "error": { "kind": "unavailable", "outcome_uncertain": true, "message": "turn timed out" }
        }),
        &opts,
        &[],
    );
    assert!(
        matches!(r_to, AiStepReply::Failed { .. }),
        "turn timeout must be Failed, got {r_to:?}"
    );

    // Permanent error kinds remain Failed even if free-text message mentions "network".
    let (r_perm, _) = DaemonStepExecutor::interpret_hub_turn_result(
        &json!({
            "status": "failed",
            "error": { "kind": "invalid_request", "message": "bad schema (not network)" }
        }),
        &opts,
        &[],
    );
    assert!(
        matches!(r_perm, AiStepReply::Failed { .. }),
        "invalid_request must be Failed, got {r_perm:?}"
    );

    // Successful output parses declared option normally.
    let (r_ok, opt_ok) = DaemonStepExecutor::interpret_hub_turn_result(
        &json!({
            "status": "completed",
            "output": "Work finished\nRESULT: done"
        }),
        &opts,
        &[],
    );
    assert!(matches!(r_ok, AiStepReply::Done { .. }));
    assert_eq!(opt_ok.as_deref(), Some("done"));
}

#[derive(Debug)]
struct ControlledLateNoExecutor {
    wf: Arc<Workflows>,
    run_id: String,
    t2_calls: Arc<AtomicUsize>,
    trigger_late_no_on_t2: bool,
}

impl StepExecutor for ControlledLateNoExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        let step_id = stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("s1")
            .to_owned();
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-10i3".to_owned(),
            step_id,
            work_kind: "task".to_owned(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-1".to_owned()),
            permission_revoked: false,
            over_spending_limit: false,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: Some(ProgramVerification {
                program: "claudeAgent".to_owned(),
                version: "2.1.358".to_owned(),
                version_tried: true,
                enforces_tools: true,
                disables_builtin_web_tools: true,
                has_unseen_egress: false,
                has_unseen_local_reads: false,
            }),
        })
    }

    fn run_task(&mut self, stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        let sid = stage.get("stage_id").and_then(Value::as_str).unwrap_or("");
        if sid == "t2" {
            self.t2_calls.fetch_add(1, Ordering::SeqCst);
            if self.trigger_late_no_on_t2 {
                // Simulate person pressing late-no WHILE `t2` is running in Phase 2.
                let res = self
                    .wf
                    .blocks_v1_late_no(json!({ "run_id": self.run_id }))
                    .unwrap();
                assert_eq!(res["outcome"], "held_for_person_decision");
            }
            return (
                AiStepReply::Done {
                    text: "Step 2 finished cleanly".to_owned(),
                    has_document: true,
                },
                Some("done".to_owned()),
            );
        }
        (
            AiStepReply::Done {
                text: "Step 1 finished cleanly".to_owned(),
                has_document: true,
            },
            Some("done".to_owned()),
        )
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        person_choice_answer(&card.question_id, "", false)
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (None, "cannot_tell".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("recorded".into(), "done".into())
    }
}

#[tokio::test]
async fn late_no_let_it_finish_commits_held_ai_result_without_restarting() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-10i3-late-no-let-finish";
    let start_resp = make_single_task_start_resp(run_id, "late-no-flow", 1);

    let base_url = spawn_scripted_server(Arc::new(move |line, _| {
        if line.contains("/runs/start") || line.contains("/where") {
            (200, start_resp.clone())
        } else if line.contains("/report") {
            (
                200,
                json!({
                    "run_id": run_id,
                    "flow": "late-no-flow",
                    "version": "1.0.0",
                    "number": 1,
                    "ended": "done",
                    "state": {}
                }),
            )
        } else {
            (200, json!({}))
        }
    }))
    .await;

    let client = BlocksV1Client::with_http_settings(
        &base_url,
        None,
        1,
        &HttpSettings {
            allow_insecure_http: true,
            ..HttpSettings::default()
        },
    )
    .unwrap();
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), client, 1);

    let start_out = run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "cmp".into(),
                flow: "late-no-flow".into(),
                inputs: json!({}),
            },
            "wk-late-no",
        )
        .await
        .unwrap();
    assert!(matches!(start_out, LoopTickOutcome::BlockReady { .. }));

    let t2_calls = Arc::new(AtomicUsize::new(0));
    let exec = ControlledLateNoExecutor {
        wf: wf.clone(),
        run_id: run_id.to_owned(),
        t2_calls: t2_calls.clone(),
        trigger_late_no_on_t2: true,
    };
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));

    // Tick 1: `t1` completes; Tick 2: `ask1` opens flow question card.
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::Stepped { .. }
    ));
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::WaitingForCard { .. }
    ));
    let q_card = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let q_cid = q_card["card"]["card_id"].as_str().unwrap().to_owned();
    let ans = wf
        .blocks_v1_answer(json!({ "card_id": q_cid, "button_id": "approve" }))
        .unwrap();
    assert_eq!(ans["status"], "accepted");

    // Tick 3: `t2` runs once; late-no arrives during `t2` -> result is held while `late_no` card
    // is open!
    let t3 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(t3, LoopTickOutcome::WaitingForCard { .. }));
    assert_eq!(t2_calls.load(Ordering::SeqCst), 1);

    let ln_card = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(ln_card["card"]["card_kind"], "late_no");
    let ln_cid = ln_card["card"]["card_id"].as_str().unwrap().to_owned();

    // Clicking "Let it finish" commits the held `t2` result on the next sweep WITHOUT starting
    // `t2` a second time!
    let let_res = wf
        .blocks_v1_answer(json!({ "card_id": ln_cid, "button_id": "let_it_finish" }))
        .unwrap();
    assert_eq!(let_res["action"], "let_it_finish");

    let t4 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(
        matches!(t4, LoopTickOutcome::ReportSaved { .. }),
        "expected held result to finish block, got {t4:?}"
    );
    assert_eq!(
        t2_calls.load(Ordering::SeqCst),
        1,
        "t2 must NOT be started a second time after Let it finish"
    );
}

#[tokio::test]
async fn message_during_report_becomes_open_wish_and_unblocks_next_block() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-10i3-msg-report";
    let b1 = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "msg-flow",
        "version": "1.0.0",
        "block": "b1",
        "number": 1,
        "ends_as_done": ["done"],
        "state": {},
        "at_limit": [],
        "parts": {},
        "settings": {},
        "texts": {},
        "app_parts": {},
        "definition": {
            "stage_id": "b1",
            "state": {},
            "inside": {
                "stages": [{
                    "kind": "task",
                    "stage_id": "t1",
                    "title": "Step 1",
                    "work": "write",
                    "brief": "Write step 1",
                    "options": ["done"],
                    "routes": { "done": { "end": "done" } }
                }]
            },
            "options": ["done", "stopped"],
            "routes": { "done": { "goto": "b2" }, "stopped": { "end": "stopped" } }
        }
    });
    let b2 = make_single_task_start_resp(run_id, "msg-flow", 2);
    let wf_in_srv = wf.clone();
    let msg_sent = Arc::new(AtomicUsize::new(0));
    let msg_sent_srv = msg_sent.clone();
    let base_url = spawn_scripted_server(Arc::new(move |line, _| {
        if line.contains("/runs/start") || line.contains("/where") {
            (200, b1.clone())
        } else if line.contains("/report") {
            // Simulate a person message arriving while the report is in flight!
            if msg_sent_srv.fetch_add(1, Ordering::SeqCst) == 0 {
                let r = wf_in_srv
                    .blocks_v1_message(json!({
                        "run_id": run_id,
                        "text": "Please also include a short summary."
                    }))
                    .unwrap();
                assert_eq!(r["held_during_report"], true);
            }
            (200, b2.clone())
        } else {
            (200, json!({}))
        }
    }))
    .await;

    let client = BlocksV1Client::with_http_settings(
        &base_url,
        None,
        1,
        &HttpSettings {
            allow_insecure_http: true,
            ..HttpSettings::default()
        },
    )
    .unwrap();
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), client, 1);
    run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "cmp".into(),
                flow: "msg-flow".into(),
                inputs: json!({}),
            },
            "wk-msg-report",
        )
        .await
        .unwrap();

    let exec = ControlledLateNoExecutor {
        wf: wf.clone(),
        run_id: run_id.to_owned(),
        t2_calls: Arc::new(AtomicUsize::new(0)),
        trigger_late_no_on_t2: false,
    };
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(exec));

    // Tick 1: b1/t1 completes and saves report; Tick 2: report is sent while message arrives and
    // server returns b2.
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::ReportSaved { .. }
    ));
    assert!(matches!(
        run_loop.tick_run(run_id, &mut port, false).await.unwrap(),
        LoopTickOutcome::BlockReady { block_number: 2 }
    ));

    // `pending_message` must be cleared and promoted to an open wish, so b2/t1 starts cleanly!
    let mv = wf.blocks_v1_load_move_state(run_id).unwrap();
    assert!(mv.pending_message.is_none());
    let t3 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(
        matches!(t3, LoopTickOutcome::Stepped { .. }),
        "b2/t1 must not stall on pending_message, got {t3:?}"
    );
}

#[tokio::test]
async fn account_ownership_write_once_and_refused_start_end_stays_ended() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());

    // Z5: write-once owner & account-scoped pending start lookup.
    wf.blocks_v1_save_run_account("run-acct-1", "acct-alpha")
        .unwrap();
    wf.blocks_v1_save_run_account("run-acct-1", "acct-beta")
        .unwrap();
    assert_eq!(
        wf.blocks_v1_load_run_account("run-acct-1").unwrap(),
        Some("acct-alpha".to_owned()),
        "second account must never overwrite first account owner"
    );
    wf.blocks_v1_record_start_sent_with_request(
        "wk-shared",
        "flow-a",
        "run-acct-1",
        Some(r#"{"run_id":"run-acct-1","computer":"c","flow":"flow-a","inputs":{}}"#),
    )
    .unwrap();
    assert!(wf
        .blocks_v1_find_pending_sent_start_for_account("wk-shared", "flow-a", Some("acct-alpha"))
        .unwrap()
        .is_some());
    assert!(wf
        .blocks_v1_find_pending_sent_start_for_account("wk-shared", "flow-a", Some("acct-beta"))
        .unwrap()
        .is_none());

    // Z6: refused `/runs/start` opens a `run_refused` card; clicking `"end_the_run"` ends the run
    // locally and stays ended across the next two sweeps without calling the server again.
    let refused_hits = Arc::new(AtomicUsize::new(0));
    let total_hits = Arc::new(AtomicUsize::new(0));
    let refused_hits_srv = refused_hits.clone();
    let total_hits_srv = total_hits.clone();
    let base_url = spawn_scripted_server(Arc::new(move |_, body| {
        total_hits_srv.fetch_add(1, Ordering::SeqCst);
        if body.get("run_id").and_then(Value::as_str) == Some("run-refused-10i3") {
            refused_hits_srv.fetch_add(1, Ordering::SeqCst);
        }
        (409, json!({ "code": "not_built_yet" }))
    }))
    .await;
    let client = BlocksV1Client::with_http_settings(
        &base_url,
        None,
        1,
        &HttpSettings {
            allow_insecure_http: true,
            ..HttpSettings::default()
        },
    )
    .unwrap();
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), client, 1);
    run_loop.set_active_account_id(Some("acct-alpha".to_owned()));

    let start_out = run_loop
        .start_run(
            &RunsStartRequest {
                run_id: "run-refused-10i3".into(),
                computer: "cmp".into(),
                flow: "flow-refused".into(),
                inputs: json!({}),
            },
            "wk-refused-10i3",
        )
        .await
        .unwrap();
    assert!(matches!(start_out, LoopTickOutcome::Refused { .. }));
    assert_eq!(refused_hits.load(Ordering::SeqCst), 1);

    let card = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-refused-10i3" }))
        .unwrap();
    assert_eq!(card["card"]["card_kind"], "run_refused");
    let cid = card["card"]["card_id"].as_str().unwrap().to_owned();

    let end_res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "end_the_run" }))
        .unwrap();
    assert_eq!(end_res["status"], "action_applied");

    // Next two caretaker sweeps must not list the ended run as open or hit the server again.
    let open_after = wf.blocks_v1_list_open_run_ids().unwrap();
    assert!(
        !open_after.iter().any(|r| r == "run-refused-10i3"),
        "ended refused start must not remain in open runs: {open_after:?}"
    );
    for _ in 0..2 {
        let swept = run_loop
            .drive_open_runs_once(|rid| {
                DaemonDriverPort::new(
                    wf.blocks_v1_db_path(),
                    Vec::new(),
                    Box::new(ControlledLateNoExecutor {
                        wf: wf.clone(),
                        run_id: rid.to_owned(),
                        t2_calls: Arc::new(AtomicUsize::new(0)),
                        trigger_late_no_on_t2: false,
                    }),
                )
            })
            .await;
        assert!(swept.iter().all(|(rid, _)| rid != "run-refused-10i3"));
    }
    assert_eq!(refused_hits.load(Ordering::SeqCst), 1);

    // Z5: pre-send ownership check refuses sending under a different account.
    let hits_before_beta = total_hits.load(Ordering::SeqCst);
    run_loop.set_active_account_id(Some("acct-beta".to_owned()));
    let blocked = run_loop
        .start_run(
            &RunsStartRequest {
                run_id: "run-acct-1".into(),
                computer: "cmp".into(),
                flow: "flow-a".into(),
                inputs: json!({}),
            },
            "wk-shared",
        )
        .await
        .unwrap();
    assert!(matches!(blocked, LoopTickOutcome::RetryLater { .. }));
    assert_eq!(
        total_hits.load(Ordering::SeqCst),
        hits_before_beta,
        "other account must never hit the server"
    );
}
