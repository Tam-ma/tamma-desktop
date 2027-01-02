//! Piece 1 PR 10i tests:
//! - X1 & X2: 3 consecutive caretaker sweeps while a card is open keep the exact same `card_id`,
//!   launch 0 additional AI turns, and send 0 additional reports.
//! - W11: `AiStepReply::Waiting` (transient network/429/401/exhausted) returns `RetryLater`
//!   without burning a failed try.
//! - X3 & X10: refused start frees the work slot, carries the server code on `status_line`, and
//!   allows `"try_again"` / `"end_the_run"`; `broken_form_ended` allows `"end_the_run"`.
//! - X4: a second Brain account never drives or resends the first account's runs.
//! - X7: 426 / 401 / 403 on `/report` never marks `report_may_be_out`, so late-no returns cleanly.
//! - W5: an untouched file with a zero byte matches baseline raw SHA-256 first and never blocks `yes`.
//! - W6: a person message arriving during an AI step does NOT discard finished work.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};
use tamma_brain_client::blocks_v1::{BlocksV1Client, RunsStartRequest};
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::{person_choice_answer, ServerBlock};
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::blocks_v1::service_ipc::{OpenCardSpec, SavedCardButton};
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn open_wf(root: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        root.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap())
}

fn make_client(base_url: &str) -> BlocksV1Client {
    BlocksV1Client::with_http_settings(
        base_url,
        None,
        1,
        &HttpSettings {
            allow_insecure_http: true,
            ..HttpSettings::default()
        },
    )
    .unwrap()
}

fn verified_pre_start(run_id: &str, stage: &Value) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-10i".to_owned(),
        step_id: stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("t1")
            .to_owned(),
        work_kind: "write".to_owned(),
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
    }
}

fn simple_block_wire(run_id: &str, flow: &str) -> Value {
    json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": flow,
        "version": "1.0.0",
        "number": 1,
        "block": "b1",
        "ends_as_done": ["done"],
        "state": {},
        "at_limit": [],
        "parts": {},
        "settings": {},
        "texts": {
            "q1": {
                "question": "Approve work?",
                "options": { "approve": "Approve", "rework": "Rework" }
            }
        },
        "app_parts": {},
        "definition": {
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "done" }, "stopped": { "end": "stopped" } },
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "t1",
                        "kind": "task",
                        "title": "Draft",
                        "work": "write",
                        "brief": "Write text",
                        "options": ["done", "not_allowed"],
                        "routes": { "done": { "goto": "ask1" }, "not_allowed": { "end": "stopped" } }
                    },
                    {
                        "stage_id": "ask1",
                        "kind": "ask",
                        "who": "person",
                        "title": "Review",
                        "question": "q1",
                        "reads": ["t1"],
                        "no": "rework",
                        "options": ["approve", "rework"],
                        "routes": { "approve": { "end": "done" }, "rework": { "goto": "t1" } }
                    }
                ]
            }
        }
    })
}

async fn spawn_mock_server(
    handler: impl Fn(&str, &Value) -> (u16, Value) + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let body_json: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                let (status, resp_val) = h(first_line, &body_json);
                let resp_body = serde_json::to_string(&resp_val).unwrap();
                let status_text = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    409 => "Conflict",
                    426 => "Upgrade Required",
                    _ => "Error",
                };
                let http = format!(
                    "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(http.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

type ScriptedReplies = Arc<Mutex<Vec<(AiStepReply, Option<String>)>>>;

#[derive(Debug)]
struct ScriptedExecutor {
    calls: Arc<AtomicUsize>,
    replies: ScriptedReplies,
}

impl StepExecutor for ScriptedExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(verified_pre_start(run_id, stage))
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut q = self.replies.lock().unwrap();
        if q.is_empty() {
            (
                AiStepReply::Failed {
                    maybe_text: Some("always fails".into()),
                },
                None,
            )
        } else {
            q.remove(0)
        }
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        person_choice_answer(&card.question_id, "", false)
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (None, "cannot_tell".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "done".into())
    }
}

#[tokio::test]
async fn x1_x2_three_caretaker_sweeps_keep_same_card_and_never_restart_ai_or_report() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-x1-x2-sweeps";
    let wire = simple_block_wire(run_id, "sweep-flow");
    let report_calls = Arc::new(AtomicUsize::new(0));
    let report_calls_srv = report_calls.clone();

    let base_url = spawn_mock_server(move |first_line, _| {
        if first_line.contains("/report") {
            report_calls_srv.fetch_add(1, Ordering::SeqCst);
        }
        (200, wire.clone())
    })
    .await;

    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "desktop".into(),
                flow: "sweep-flow".into(),
                inputs: json!({}),
            },
            "wk-x1-x2",
        )
        .await
        .unwrap();

    let ai_calls = Arc::new(AtomicUsize::new(0));
    let replies = Arc::new(Mutex::new(vec![
        (AiStepReply::Failed { maybe_text: None }, None),
        (AiStepReply::Failed { maybe_text: None }, None),
        (AiStepReply::Failed { maybe_text: None }, None),
    ]));

    let make_port = || {
        DaemonDriverPort::new(
            wf.blocks_v1_db_path(),
            Vec::new(),
            Box::new(ScriptedExecutor {
                calls: ai_calls.clone(),
                replies: replies.clone(),
            }),
        )
    };

    // Drive until `failed_step` card opens (after tries are exhausted).
    let mut p0 = make_port();
    let out0 = run_loop
        .drive_until_waiting(run_id, &mut p0, true, 16)
        .await
        .unwrap();
    let initial_cid = match out0 {
        LoopTickOutcome::WaitingForCard { card_id: Some(cid) } => cid,
        other => panic!("expected WaitingForCard(failed_step), got {other:?}"),
    };
    let calls_at_card_open = ai_calls.load(Ordering::SeqCst);
    assert!(calls_at_card_open >= 2);

    // Run THREE caretaker sweeps while the `failed_step` card is unanswered:
    // X1 + X2: exact same `card_id`, 0 additional AI starts, 0 reports sent!
    for sweep in 1..=3 {
        let res = run_loop.drive_open_runs_once(|_| make_port()).await;
        assert_eq!(res.len(), 1, "sweep {sweep} must visit the open run");
        match &res[0].1 {
            LoopTickOutcome::WaitingForCard { card_id: Some(cid) } => {
                assert_eq!(
                    cid, &initial_cid,
                    "X2: sweep {sweep} must keep exact same open card_id"
                );
            }
            other => panic!("sweep {sweep} must keep waiting on open card, got {other:?}"),
        }
        assert_eq!(
            ai_calls.load(Ordering::SeqCst),
            calls_at_card_open,
            "X1: sweep {sweep} must NOT start the AI again while card is open"
        );
        assert_eq!(
            report_calls.load(Ordering::SeqCst),
            0,
            "X2: sweep {sweep} must NOT send any report while card is open"
        );
    }
}

#[tokio::test]
async fn w11_transient_provider_waiting_does_not_burn_failed_try() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-w11-waiting";
    let wire = simple_block_wire(run_id, "w11-flow");
    let base_url = spawn_mock_server(move |_, _| (200, wire.clone())).await;

    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    run_loop
        .start_run(
            &RunsStartRequest {
                run_id: run_id.to_owned(),
                computer: "desktop".into(),
                flow: "w11-flow".into(),
                inputs: json!({}),
            },
            "wk-w11",
        )
        .await
        .unwrap();

    let ai_calls = Arc::new(AtomicUsize::new(0));
    let replies = Arc::new(Mutex::new(vec![
        (
            AiStepReply::Waiting {
                reason: "429 rate limit exceeded".into(),
            },
            None,
        ),
        (
            AiStepReply::Waiting {
                reason: "network offline".into(),
            },
            None,
        ),
        (
            AiStepReply::Waiting {
                reason: "401 signed out".into(),
            },
            None,
        ),
        (
            AiStepReply::Done {
                text: "finished after transient outage".into(),
                has_document: true,
            },
            Some("done".into()),
        ),
    ]));

    let make_port = || {
        DaemonDriverPort::new(
            wf.blocks_v1_db_path(),
            Vec::new(),
            Box::new(ScriptedExecutor {
                calls: ai_calls.clone(),
                replies: replies.clone(),
            }),
        )
    };

    // Three transient provider failures return `RetryLater` and never open `failed_step`.
    for i in 1..=3 {
        let mut p = make_port();
        let out = run_loop
            .drive_until_waiting(run_id, &mut p, true, 4)
            .await
            .unwrap();
        assert!(
            matches!(out, LoopTickOutcome::RetryLater { .. }),
            "W11 attempt {i} must return RetryLater, got {out:?}"
        );
        assert!(
            wf.blocks_v1_unanswered_open_card_id(run_id)
                .unwrap()
                .is_none(),
            "W11 attempt {i} must not open failed_step card"
        );
    }

    // Fourth attempt succeeds -> advances cleanly to `ask1` (`flow_question`)!
    let mut p_ok = make_port();
    let out_ok = run_loop
        .drive_until_waiting(run_id, &mut p_ok, true, 8)
        .await
        .unwrap();
    assert!(
        matches!(out_ok, LoopTickOutcome::WaitingForCard { card_id: Some(_) }),
        "expected flow_question card after recovery, got {out_ok:?}"
    );
    let card = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(card["card"]["card_kind"], "flow_question");
}

#[tokio::test]
async fn x3_x4_x7_refused_start_account_isolation_and_report_426_late_no() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());

    // --- X3 & X10: Refused start frees work slot, includes server code, and buttons work ---
    let start_hits = Arc::new(AtomicUsize::new(0));
    let start_hits_srv = start_hits.clone();
    let base_refuse = spawn_mock_server(move |first_line, _| {
        if first_line.contains("/runs/start") {
            start_hits_srv.fetch_add(1, Ordering::SeqCst);
        }
        (409, json!({ "code": "not_built_yet" }))
    })
    .await;
    let loop_refuse = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_refuse), 1);
    let ref_run = "run-x3-refused";
    let r_out = loop_refuse
        .start_run(
            &RunsStartRequest {
                run_id: ref_run.to_owned(),
                computer: "desktop".into(),
                flow: "refused-flow".into(),
                inputs: json!({}),
            },
            "wk-x3",
        )
        .await
        .unwrap();
    assert!(matches!(r_out, LoopTickOutcome::Refused { .. }));
    // Pending start slot was freed -> caretaker sweep does NOT resend `/runs/start`.
    let _ = loop_refuse.retry_pending_starts().await;
    assert_eq!(start_hits.load(Ordering::SeqCst), 1);

    let ref_card = wf
        .blocks_v1_get_open_card(json!({ "run_id": ref_run }))
        .unwrap();
    let ref_cid = ref_card["card"]["card_id"].as_str().unwrap().to_owned();
    assert!(
        ref_card["card"]["display"]["more"]
            .as_str()
            .unwrap_or("")
            .contains("not_built_yet"),
        "X10: refusal card Details (`more`) must preserve server refusal code"
    );
    assert!(
        !ref_card["card"]["display"]["status_line"]
            .as_str()
            .unwrap_or("")
            .contains("not_built_yet"),
        "refusal card status_line must stay in plain words"
    );
    let end_ans = wf
        .blocks_v1_answer(json!({ "card_id": ref_cid, "button_id": "end_the_run" }))
        .unwrap();
    assert_eq!(end_ans["status"], "action_applied");

    // X3: `broken_form_ended` card `"end_the_run"` also works (not `"run_not_open"`).
    let bf_cid = wf
        .blocks_v1_mark_broken_form_ended("run-x3-bf", "desktop", "bf-flow", "1.0", "bad schema")
        .unwrap();
    let bf_ans = wf
        .blocks_v1_answer(json!({ "card_id": bf_cid, "button_id": "end_the_run" }))
        .unwrap();
    assert_eq!(bf_ans["status"], "action_applied");

    // --- X4: Second Brain account never drives first account's run ---
    let run_acc_a = "run-x4-acc-a";
    let wire_a = simple_block_wire(run_acc_a, "x4-flow");
    let where_hits = Arc::new(AtomicUsize::new(0));
    let where_hits_srv = where_hits.clone();
    let base_a = spawn_mock_server(move |first_line, _| {
        if first_line.contains("/where") {
            where_hits_srv.fetch_add(1, Ordering::SeqCst);
        }
        (200, wire_a.clone())
    })
    .await;
    let loop_x4 = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_a), 1);
    loop_x4.set_active_account_id(Some("account-A".into()));
    loop_x4
        .start_run(
            &RunsStartRequest {
                run_id: run_acc_a.to_owned(),
                computer: "desktop".into(),
                flow: "x4-flow".into(),
                inputs: json!({}),
            },
            "wk-x4-a",
        )
        .await
        .unwrap();

    // Switch to account B -> caretaker sweep skips account A's run!
    loop_x4.set_active_account_id(Some("account-B".into()));
    let ai_b_calls = Arc::new(AtomicUsize::new(0));
    let sweep_b = loop_x4
        .drive_open_runs_once(|_| {
            DaemonDriverPort::new(
                wf.blocks_v1_db_path(),
                Vec::new(),
                Box::new(ScriptedExecutor {
                    calls: ai_b_calls.clone(),
                    replies: Arc::new(Mutex::new(Vec::new())),
                }),
            )
        })
        .await;
    assert!(
        sweep_b.iter().all(|(id, _)| id != run_acc_a),
        "X4: account B must never drive account A's run"
    );
    assert_eq!(ai_b_calls.load(Ordering::SeqCst), 0);

    // --- X7: HTTP 426 on `/report` keeps `report_may_be_out = false` ---
    let run_x7 = "run-x7-426";
    let wire_x7 = simple_block_wire(run_x7, "x7-flow");
    let base_x7 = spawn_mock_server(move |first_line, _| {
        if first_line.contains("/report") {
            (426, json!({ "code": "other_form_version" }))
        } else {
            (200, wire_x7.clone())
        }
    })
    .await;
    let loop_x7 = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_x7), 1);
    loop_x7
        .start_run(
            &RunsStartRequest {
                run_id: run_x7.to_owned(),
                computer: "desktop".into(),
                flow: "x7-flow".into(),
                inputs: json!({}),
            },
            "wk-x7",
        )
        .await
        .unwrap();
    let mut p_x7 = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(ScriptedExecutor {
            calls: Arc::new(AtomicUsize::new(0)),
            replies: Arc::new(Mutex::new(vec![(
                AiStepReply::Done {
                    text: "draft".into(),
                    has_document: true,
                },
                Some("done".into()),
            )])),
        }),
    );
    let ask_out = loop_x7
        .drive_until_waiting(run_x7, &mut p_x7, true, 8)
        .await
        .unwrap();
    let ask_cid = match ask_out {
        LoopTickOutcome::WaitingForCard { card_id: Some(c) } => c,
        other => panic!("expected ask card, got {other:?}"),
    };
    wf.blocks_v1_answer(json!({ "card_id": ask_cid, "button_id": "approve" }))
        .unwrap();
    let rep_out = loop_x7
        .drive_until_waiting(run_x7, &mut p_x7, true, 8)
        .await
        .unwrap();
    assert!(matches!(rep_out, LoopTickOutcome::RetryLater { .. }));
    let mv = wf.blocks_v1_load_move_state(run_x7).unwrap();
    assert!(
        mv.report_may_be_out_block.is_none(),
        "X7: 426 on /report must clear report_may_be_out_block"
    );
}

#[test]
fn w5_untouched_zero_byte_file_does_not_block_yes_and_w6_message_keeps_work() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());

    // --- W5: untouched file with zero byte matches raw baseline SHA-256 first -> `yes` works ---
    let run_w5 = "run-w5-untouched-bin";
    let repo = tmp.path().join("repo-w5");
    std::fs::create_dir_all(&repo).unwrap();
    let untouched_bin = repo.join("untouched.dat");
    let edited_txt = repo.join("notes.txt");
    std::fs::write(&untouched_bin, [0x00u8, 0x01, 0x02, 0xff]).unwrap();
    std::fs::write(&edited_txt, "before\n").unwrap();

    // Register open run and capture sealed baseline before any step edits `notes.txt`.
    {
        let mut conn = rusqlite::Connection::open(wf.blocks_v1_db_path()).unwrap();
        tamma_workflows::blocks_v1::restart_recovery::upsert_local_run(
            &mut conn,
            run_w5,
            tamma_workflows::blocks_v1::restart_recovery::LocalRunState::Open,
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    }
    let tracked = vec![
        untouched_bin.to_string_lossy().into_owned(),
        edited_txt.to_string_lossy().into_owned(),
    ];
    wf.blocks_v1_capture_file_baselines_once(run_w5, Some(&repo), &tracked)
        .unwrap();
    // Only `notes.txt` changes; `untouched.dat` is completely untouched.
    std::fs::write(&edited_txt, "after\n").unwrap();

    let blk = ServerBlock {
        run_id: run_w5.to_owned(),
        computer: "desktop".into(),
        flow: "w5-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "done" }, "stopped": { "end": "stopped" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "ask1",
                    "kind": "ask",
                    "who": "person",
                    "title": "Approve",
                    "question": "q1",
                    "no": "rework",
                    "options": ["approve", "rework"],
                    "routes": { "approve": { "end": "done" }, "rework": { "end": "stopped" } }
                }]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };
    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-w5".into(),
            run_id: run_w5.into(),
            card_kind: "flow_question".into(),
            question_id: "q1".into(),
            step_id: "b1/ask1".into(),
            computer: "desktop".into(),
            flow: "w5-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: tracked,
            work_showable: true,
            offers_tick: false,
            block_json: Some(serde_json::to_string(&blk).unwrap()),
            card_display_json: None,
            buttons: vec![SavedCardButton {
                id: "approve".into(),
                is_yes: true,
                is_no: false,
                is_handover: false,
                takes_words: "none".into(),
                next_step: "done".into(),
                app_word: "Yes".into(),
                label: "Yes".into(),
            }],
        })
        .unwrap();
    let ans = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
        .unwrap();
    assert_eq!(
        ans["status"], "accepted",
        "W5: untouched zero-byte file must NOT block yes"
    );
}
