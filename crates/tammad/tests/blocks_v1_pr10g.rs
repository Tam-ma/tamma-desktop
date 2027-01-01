//! Integration tests for `blocks.v1` piece 1 PR 10g:
//! - U3: Caretaker sweeps open runs (`where` first) and tracks `RetryLater` wait status.
//! - U5: Restart `where` validates against waiting report and applies counter resets (same logic
//!   as 409 recovery); real contradictions still show `where_block_mismatch`.
//! - U6: Lost-start retry reuses the EXACT SAME `run_id` and never errors on a second press for
//!   the same `work_key`.
//! - U7: Dynamic per-request auth sends fresh `Authorization: Bearer` + `x-tamma-dpop` headers
//!   and treats signed-out as `RetryLater` (`ReauthRequired`), never ending the run.
//! - U8: Report refusals persist a visible `run_refused` card; broken forms persist
//!   `broken_form_ended` and send `POST /v1/runs/end` to the server.
//! - V4 & V8: Binary files strip `yes` while remaining visible on the card; `GoOnWithoutIt`
//!   resets `__partial__:<step>`.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tamma_brain_client::blocks_v1::{
    AuthHeadersFuture, BlocksV1Client, DynamicRequestAuth, RequestAuth, RunsReportRequest,
    RunsStartRequest,
};
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::{person_choice_answer, ServerBlock};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::blocks_v1::service_ipc::{
    OpenCardSpec, PersistedRunExpectation, SavedCardButton,
};
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn open_wf(root: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        root.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let wf = Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    Arc::new(wf)
}

fn make_client(base_url: &str) -> BlocksV1Client {
    let settings = HttpSettings {
        allow_insecure_http: true,
        ..HttpSettings::default()
    };
    BlocksV1Client::with_http_settings(base_url, None, 1, &settings).unwrap()
}

fn make_block(run_id: &str, number: u64, block_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "desktop-test".to_owned(),
        flow: "pr10g-flow".to_owned(),
        version: "1".to_owned(),
        number,
        definition: json!({
            "stage_id": block_id,
            "title": format!("Block {number}"),
            "state": {},
            "options": ["done"],
            "inside": {
                "stages": [
                    {
                        "stage_id": "t1",
                        "kind": "task",
                        "title": "Work step",
                        "work": "write",
                        "brief": "Do work",
                        "options": ["done"],
                        "routes": { "done": { "goto": "ask1" } }
                    },
                    {
                        "stage_id": "ask1",
                        "kind": "ask",
                        "title": "Review",
                        "question": "q1",
                        "who": "person",
                        "reads": [format!("{block_id}/t1")],
                        "options": ["approve", "rework"],
                        "no": "rework",
                        "routes": {
                            "approve": { "end": "done" },
                            "rework": { "goto": "t1" }
                        }
                    }
                ]
            },
            "routes": { "done": { "end": "completed" } }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".to_owned()],
        inputs: Map::new(),
        initial_state: Map::new(),
    }
}

fn wire_block_json(blk: &ServerBlock, block_name: &str, at_limit: Value) -> Value {
    json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": blk.run_id,
        "flow": blk.flow,
        "version": blk.version,
        "number": blk.number,
        "block": block_name,
        "definition": blk.definition,
        "parts": blk.parts,
        "settings": blk.settings,
        "texts": blk.texts,
        "ends_as_done": blk.ends_as_done,
        "state": blk.initial_state,
        "at_limit": at_limit,
        "app_parts": {}
    })
}

#[derive(Debug)]
struct SimpleExecutor;

impl StepExecutor for SimpleExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-10g".to_owned(),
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
                program: "codex".to_owned(),
                version: "1.0".to_owned(),
                version_tried: true,
                enforces_tools: true,
                disables_builtin_web_tools: true,
                has_unseen_egress: false,
                has_unseen_local_reads: false,
            }),
        })
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        (
            AiStepReply::Done {
                text: "done work".to_owned(),
                has_document: true,
            },
            Some("done".to_owned()),
        )
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        person_choice_answer(&card.question_id, "approve", false)
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (Some("ok".into()), "ok".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("ok".into(), "done".into())
    }
}

async fn spawn_static_server(status_line: &'static str, body: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let body_c = body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_c.len(),
                    body_c
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

/// U5: After a restart while a report is waiting, if the server accepted the report and its route
/// reset an exhausted outer counter, `where` must accept the next block cleanly with NO mismatch
/// card; if the route did NOT reset that counter, a missing `at_limit` entry still shows the
/// mismatch card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn u5_restart_where_applies_pending_report_counter_reset() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());

    // Case A: route resets `outer_c` -> server returns block 2 with `at_limit: []` -> healthy!
    let run_ok = "run-u5-ok";
    let blk1 = make_block(run_ok, 1, "b1");
    let blk2 = make_block(run_ok, 2, "b2");
    let routes_with_reset = json!({
        "done": { "goto": "b2", "reset": ["outer_c"] }
    });
    let exp_ok = PersistedRunExpectation {
        run_id: run_ok.to_owned(),
        computer: blk1.computer.clone(),
        flow: blk1.flow.clone(),
        version: blk1.version.clone(),
        current_block_json: Some(serde_json::to_string(&blk1).unwrap()),
        reported_block_routes_json: Some(routes_with_reset.to_string()),
        run_inputs_json: "{}".to_owned(),
        reported_state_json: "{}".to_owned(),
        exhausted_outer_counters_json: json!(["outer_c"]).to_string(),
        last_server_fingerprint: Some("fp-1".to_owned()),
    };
    {
        let mut c = Connection::open(wf.blocks_v1_db_path()).unwrap();
        restart_recovery::upsert_local_run(
            &mut c,
            run_ok,
            LocalRunState::Open,
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    }
    wf.blocks_v1_save_expectation_and_block(&exp_ok, Some(&blk1), 1, false, false)
        .unwrap()
        .unwrap();
    // Save pending report for block 1 (`result: "done"`).
    let pending_rep = RunsReportRequest {
        computer: blk1.computer.clone(),
        run_id: run_ok.to_owned(),
        flow: blk1.flow.clone(),
        version: blk1.version.clone(),
        block: "b1".to_owned(),
        number: 1,
        result: "done".to_owned(),
        state: json!({}),
    };
    {
        let c = Connection::open(wf.blocks_v1_db_path()).unwrap();
        let mut mst = one_move::load_state(&c, run_ok).unwrap();
        mst.pending_report = Some(serde_json::to_string(&pending_rep).unwrap());
        one_move::save_state(&c, &mst, "2026-12-31T00:00:01Z").unwrap();
    }
    let where_body_ok = wire_block_json(&blk2, "b2", json!([])).to_string();
    let url_ok = spawn_static_server("200 OK", where_body_ok).await;
    let loop_ok = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&url_ok), 1);
    let mut port_ok =
        DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(SimpleExecutor));
    let out_ok = loop_ok.tick_run(run_ok, &mut port_ok, true).await.unwrap();
    assert!(
        !matches!(out_ok, LoopTickOutcome::MismatchCard { .. }),
        "U5: healthy restart with counter reset must not show mismatch card, got {out_ok:?}"
    );

    // Case B: route does NOT reset `outer_c` -> missing `outer_c` in `at_limit` MUST show mismatch!
    let run_bad = "run-u5-bad";
    let blk1_b = make_block(run_bad, 1, "b1");
    let mut blk2_b = make_block(run_bad, 2, "b2");
    // Give block 2 a top-level route referencing `loop: "outer_c"` so `block_mentions_counter`
    // requires `outer_c` in `at_limit` when it was not reset.
    blk2_b.definition["routes"]["done"] = json!({ "goto": "b2", "loop": "outer_c" });
    let routes_no_reset = json!({
        "done": { "goto": "b2" }
    });
    let exp_bad = PersistedRunExpectation {
        run_id: run_bad.to_owned(),
        computer: blk1_b.computer.clone(),
        flow: blk1_b.flow.clone(),
        version: blk1_b.version.clone(),
        current_block_json: Some(serde_json::to_string(&blk1_b).unwrap()),
        reported_block_routes_json: Some(routes_no_reset.to_string()),
        run_inputs_json: "{}".to_owned(),
        reported_state_json: "{}".to_owned(),
        exhausted_outer_counters_json: json!(["outer_c"]).to_string(),
        last_server_fingerprint: Some("fp-1".to_owned()),
    };
    {
        let mut c = Connection::open(wf.blocks_v1_db_path()).unwrap();
        restart_recovery::upsert_local_run(
            &mut c,
            run_bad,
            LocalRunState::Open,
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    }
    wf.blocks_v1_save_expectation_and_block(&exp_bad, Some(&blk1_b), 1, false, false)
        .unwrap()
        .unwrap();
    let pending_rep_b = RunsReportRequest {
        computer: blk1_b.computer.clone(),
        run_id: run_bad.to_owned(),
        flow: blk1_b.flow.clone(),
        version: blk1_b.version.clone(),
        block: "b1".to_owned(),
        number: 1,
        result: "done".to_owned(),
        state: json!({}),
    };
    {
        let c = Connection::open(wf.blocks_v1_db_path()).unwrap();
        let mut mst = one_move::load_state(&c, run_bad).unwrap();
        mst.pending_report = Some(serde_json::to_string(&pending_rep_b).unwrap());
        one_move::save_state(&c, &mst, "2026-12-31T00:00:01Z").unwrap();
    }
    let where_body_bad = wire_block_json(&blk2_b, "b2", json!([])).to_string();
    let url_bad = spawn_static_server("200 OK", where_body_bad).await;
    let loop_bad = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&url_bad), 1);
    let mut port_bad =
        DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(SimpleExecutor));
    let out_bad = loop_bad
        .tick_run(run_bad, &mut port_bad, true)
        .await
        .unwrap();
    assert!(
        matches!(out_bad, LoopTickOutcome::MismatchCard { .. }),
        "U5: real contradiction without reset must show mismatch card, got {out_bad:?}"
    );
}

/// U3 + U6: A lost start (503) is kept with its `run_id`, a second press for the same `work_key`
/// reuses that exact `run_id`, and `drive_open_runs_once` retries it and drives the run forward.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn u3_u6_caretaker_retries_lost_start_with_same_run_id_and_drives_open_run() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "11111111-1111-4111-8111-111111111111";
    let blk1 = make_block(run_id, 1, "b1");
    let body_200 = wire_block_json(&blk1, "b1", json!([])).to_string();

    let server_ready = Arc::new(AtomicBool::new(false));
    let seen_run_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ready_c = server_ready.clone();
    let ids_c = seen_run_ids.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let ready_i = ready_c.clone();
            let ids_i = ids_c.clone();
            let b200 = body_200.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                if let Some(pos) = req_text.find("\r\n\r\n") {
                    if let Ok(v) = serde_json::from_str::<Value>(&req_text[pos + 4..]) {
                        if let Some(rid) = v.get("run_id").and_then(Value::as_str) {
                            ids_i.lock().unwrap().push(rid.to_owned());
                        }
                    }
                }
                let resp = if ready_i.load(Ordering::SeqCst) {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        b200.len(),
                        b200
                    )
                } else {
                    "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_owned()
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let base_url = format!("http://{addr}");
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    let req = RunsStartRequest {
        run_id: run_id.to_owned(),
        computer: blk1.computer.clone(),
        flow: blk1.flow.clone(),
        inputs: json!({}),
    };

    // 1. First start gets 503 -> RetryLater, waiting_reason populated, pending start saved.
    let out1 = run_loop.start_run(&req, "work-item-42").await.unwrap();
    assert!(matches!(out1, LoopTickOutcome::RetryLater { .. }));
    assert!(run_loop.waiting_reason(run_id).is_some());

    // 2. Second press for the SAME work_key returns the existing run_id instead of erroring!
    let second_id = wf
        .blocks_v1_record_start_sent_with_request(
            "work-item-42",
            &blk1.flow,
            "22222222-2222-4222-8222-222222222222",
            None,
        )
        .unwrap();
    assert_eq!(second_id, run_id);

    // 3. Server comes back online -> Retry-After deadline was recorded from the 503; clearing
    // deadlines on reconnect lets caretaker retry the SAME run_id immediately and drive it to the
    // person card!
    assert!(
        run_loop.is_in_retry_backoff(run_id),
        "X8: 503 with Retry-After: 1 must record a per-run retry deadline"
    );
    server_ready.store(true, Ordering::SeqCst);
    run_loop.clear_retry_deadlines();
    let results = run_loop
        .drive_open_runs_once(|_| {
            DaemonDriverPort::new(wf.blocks_v1_db_path(), Vec::new(), Box::new(SimpleExecutor))
        })
        .await;
    assert!(
        results
            .iter()
            .any(|(id, o)| id == run_id && matches!(o, LoopTickOutcome::WaitingForCard { .. })),
        "caretaker must retry lost start and drive run to waiting card: {results:?}"
    );
    let ids = seen_run_ids.lock().unwrap();
    assert!(ids.len() >= 2);
    assert!(ids.iter().all(|id| id == run_id));
}

struct MockDynamicAuth {
    signed_in: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

impl DynamicRequestAuth for MockDynamicAuth {
    fn auth_headers<'a>(&'a self, method: &'a str, path: &'a str) -> AuthHeadersFuture<'a> {
        let method = method.to_owned();
        let path = path.to_owned();
        Box::pin(async move {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if !self.signed_in.load(Ordering::SeqCst) {
                return None;
            }
            Some((format!("seat-tok-{n}"), format!("dpop-{method}-{path}-{n}")))
        })
    }

    fn signed_in_identity(&self) -> Option<String> {
        self.signed_in
            .load(Ordering::SeqCst)
            .then(|| "mock-u7-acct".to_owned())
    }
}

/// U7: Dynamic per-request auth sends fresh `Authorization: Bearer` and `x-tamma-dpop` headers
/// on every call; signed-out returns `RetryLater` (`ReauthRequired`), never ending the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn u7_dynamic_auth_sends_fresh_headers_and_signed_out_waits() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "33333333-3333-4333-8333-333333333333";
    let blk1 = make_block(run_id, 1, "b1");
    let body_200 = wire_block_json(&blk1, "b1", json!([])).to_string();

    let saw_auth = Arc::new(AtomicBool::new(false));
    let saw_dpop = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let sa = saw_auth.clone();
    let sd = saw_dpop.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let sa_i = sa.clone();
            let sd_i = sd.clone();
            let b200 = body_200.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                if req_text.contains("authorization: bearer seat-tok-") {
                    sa_i.store(true, Ordering::SeqCst);
                }
                if req_text.contains("x-tamma-dpop: dpop-post-/v1/runs/start-") {
                    sd_i.store(true, Ordering::SeqCst);
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    b200.len(),
                    b200
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let signed_in = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let client = make_client(&format!("http://{addr}")).with_auth(RequestAuth {
        bearer_token: None,
        dpop_signer: None,
        dynamic_auth: Some(Arc::new(MockDynamicAuth {
            signed_in: signed_in.clone(),
            calls: calls.clone(),
        })),
    });
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), client, 1);
    let req = RunsStartRequest {
        run_id: run_id.to_owned(),
        computer: blk1.computer.clone(),
        flow: blk1.flow.clone(),
        inputs: json!({}),
    };

    // Signed out -> RetryLater (waiting, never ended) without attempting HTTP send (BB9).
    let out_signed_out = run_loop.start_run(&req, "work-u7").await.unwrap();
    assert!(matches!(out_signed_out, LoopTickOutcome::RetryLater { .. }));
    assert!(!saw_auth.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Signed in -> sends fresh Bearer + DPoP and succeeds!
    signed_in.store(true, Ordering::SeqCst);
    let out_signed_in = run_loop.start_run(&req, "work-u7").await.unwrap();
    assert!(matches!(
        out_signed_in,
        LoopTickOutcome::BlockReady { block_number: 1 }
    ));
    assert!(saw_auth.load(Ordering::SeqCst));
    assert!(saw_dpop.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// U8 + V4 + V8:
/// - U8: Server refusal on start persists a visible `run_refused` card (never silent).
/// - V4: Binary file is shown on the card as `"binary"` AND strips `yes`.
/// - V8: `GoOnWithoutIt` resets `__partial__:<step>` in `blocks_v1_step_tries`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn u8_refusal_card_v4_binary_strips_yes_and_v8_partial_reset() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());

    // U8: 400 `unknown_field` (known refusal pair) persists a visible `run_refused` card!
    let url_400 = spawn_static_server(
        "400 Bad Request",
        json!({ "code": "unknown_field" }).to_string(),
    )
    .await;
    let run_ref = "44444444-4444-4444-8444-444444444444";
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&url_400), 1);
    let req = RunsStartRequest {
        run_id: run_ref.to_owned(),
        computer: "desktop-test".to_owned(),
        flow: "pr10g-flow".to_owned(),
        inputs: json!({}),
    };
    let out = run_loop.start_run(&req, "work-u8").await.unwrap();
    assert!(matches!(out, LoopTickOutcome::Refused { .. }));
    let oc_ref = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_ref }))
        .unwrap();
    assert_eq!(oc_ref["card"]["card_kind"], "run_refused");

    // V4: binary tracked file stays visible on the card AND strips `yes`!
    let bin_path = tmp.path().join("blob.bin");
    std::fs::write(&bin_path, [0xffu8, 0xfe, 0x00, 0x01]).unwrap();
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-v4".into(),
            run_id: "run-v4".into(),
            card_kind: "flow_question".into(),
            question_id: "q1".into(),
            step_id: "b1/ask1".into(),
            computer: "desktop".into(),
            flow: "pr10g-flow".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![bin_path.to_string_lossy().into_owned()],
            work_showable: true,
            offers_tick: false,
            buttons: vec![
                SavedCardButton {
                    id: "approve".into(),
                    label: "Approve".into(),
                    app_word: "Approve".into(),
                    is_yes: true,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: String::new(),
                },
                SavedCardButton {
                    id: "rework".into(),
                    label: "Rework".into(),
                    app_word: "Rework".into(),
                    is_yes: false,
                    is_no: true,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: String::new(),
                },
            ],
            block_json: None,
            card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
        })
        .unwrap();
    let oc_v4 = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-v4" }))
        .unwrap();
    assert_eq!(
        oc_v4["card"]["display"]["changed_files"][0]["state"],
        "binary"
    );
    let has_yes = oc_v4["card"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["is_yes"] == true);
    assert!(!has_yes, "V4: binary tracked file must strip yes");

    // V8: `GoOnWithoutIt` on a `failed_step` card resets `__partial__:<step>`!
    let run_v8 = "run-v8-partial-reset";
    let mut blk_v8 = make_block(run_v8, 1, "b1");
    blk_v8.definition["inside"]["stages"][0]["without_it"] = json!({ "goto": "ask1" });
    let exp_v8 = PersistedRunExpectation {
        run_id: run_v8.to_owned(),
        computer: blk_v8.computer.clone(),
        flow: blk_v8.flow.clone(),
        version: blk_v8.version.clone(),
        current_block_json: Some(serde_json::to_string(&blk_v8).unwrap()),
        reported_block_routes_json: None,
        run_inputs_json: "{}".to_owned(),
        reported_state_json: "{}".to_owned(),
        exhausted_outer_counters_json: "[]".to_owned(),
        last_server_fingerprint: None,
    };
    wf.blocks_v1_save_expectation_and_block(&exp_v8, Some(&blk_v8), 1, false, false)
        .unwrap()
        .unwrap();
    {
        let c = Connection::open(wf.blocks_v1_db_path()).unwrap();
        c.execute(
            "INSERT OR REPLACE INTO blocks_v1_step_tries (
                run_id, step_id, try_count, last_content_digest, awaiting_missing_document,
                last_failed_reason, updated_at
            ) VALUES (?1, '__partial__:b1/t1', 2, NULL, 1, 'sha-v1', '2026-12-31T00:00:00Z')",
            [run_v8],
        )
        .unwrap();
    }
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-v8".into(),
            run_id: run_v8.into(),
            card_kind: "failed_step".into(),
            question_id: "failed_step".into(),
            step_id: "b1/t1".into(),
            computer: blk_v8.computer.clone(),
            flow: blk_v8.flow.clone(),
            version: blk_v8.version.clone(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            buttons: vec![],
            block_json: Some(serde_json::to_string(&blk_v8).unwrap()),
            card_display_json: Some(json!({ "card_kind": "failed_step" }).to_string()),
        })
        .unwrap();
    let ans_v8 = wf
        .blocks_v1_answer(json!({
            "card_id": "card-v8",
            "button_id": "go_on_without_it"
        }))
        .unwrap();
    assert_eq!(ans_v8["status"], "action_applied");
    let conn_v8 = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let remaining_partial: i64 = conn_v8
        .query_row(
            "SELECT COUNT(*) FROM blocks_v1_step_tries
             WHERE run_id = ?1 AND step_id = '__partial__:b1/t1'",
            [run_v8],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        remaining_partial, 0,
        "V8: GoOnWithoutIt must reset __partial__:<step> try row"
    );
}
