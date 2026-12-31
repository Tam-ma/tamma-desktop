//! Real-loop playback with real files and production fault-switch mutation proofs (PR 10e:
//! T4, T5, T6).
//!
//! - Every played scene runs through `BlocksV1RunLoop` + `DaemonDriverPort` + real temp files +
//!   real `blocks_v1.answer` / `blocks_v1.late_no` / `blocks_v1.open_card`.
//! - Zero observations are derived from test inputs; every assertion reads SQLite, persisted
//!   open-card payloads, executor invocation counts, or ordered loopback HTTP event logs.
//! - Every one of the five priority fixture files has a real production rule-removal mutation
//!   proof using `RunnerFaults` switches in `runner.rs` / `driver.rs` / `blocks_v1_loop.rs`, plus
//!   bidirectional swap-expect mutation checks on real fixture cases.
//! - Cases whose scenes are not played through the loop are recorded honestly in `not_played` by
//!   name with reason.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tamma_brain_client::blocks_v1::BlocksV1Client;
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{Answerer, CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::{BlockDriver, DriverOutcome, ServerBlock};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::{AiStepReply, RunnerFaults};
use tamma_workflows::blocks_v1::service_ipc::{
    OpenCardSpec, PersistedRunExpectation, SavedCardButton,
};
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn open_wf(dir: &Path) -> Arc<Workflows> {
    let cfg = WorkflowsConfig::new(
        dir.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let wf = Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_blocks_v1_private_values(vec!["priv-custom-secret-777".to_owned()]);
    Arc::new(wf)
}

fn make_client(base_url: &str) -> BlocksV1Client {
    let settings = HttpSettings {
        allow_insecure_http: true,
        ..HttpSettings::default()
    };
    BlocksV1Client::with_http_settings(base_url, None, 1, &settings).unwrap()
}

fn fixture_cases(filename: &str) -> Vec<(String, Value)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tamma-workflows/tests/fixtures/blocks_v1_r18/messages")
        .join(filename);
    let raw = std::fs::read_to_string(&path).unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let name = c["name"].as_str().unwrap().to_owned();
            (name, c.clone())
        })
        .collect()
}

#[derive(Debug)]
struct RealPlaybackExecutor {
    task_reply: AiStepReply,
    task_option: Option<String>,
    account_id: Option<String>,
    task_calls: Arc<AtomicUsize>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl RealPlaybackExecutor {
    fn done(
        text: &str,
        task_calls: Arc<AtomicUsize>,
        events: Arc<Mutex<Vec<&'static str>>>,
    ) -> Self {
        Self {
            task_reply: AiStepReply::Done {
                text: text.to_owned(),
                has_document: true,
            },
            task_option: Some("done".to_owned()),
            account_id: Some("acct-pb".into()),
            task_calls,
            events,
        }
    }

    fn only_a_part(
        text: &str,
        task_calls: Arc<AtomicUsize>,
        events: Arc<Mutex<Vec<&'static str>>>,
    ) -> Self {
        Self {
            task_reply: AiStepReply::OnlyAPart {
                text: text.to_owned(),
            },
            task_option: Some("a_part".to_owned()),
            account_id: Some("acct-pb".into()),
            task_calls,
            events,
        }
    }

    fn ai_failed(task_calls: Arc<AtomicUsize>, events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            task_reply: AiStepReply::Failed { maybe_text: None },
            task_option: None,
            account_id: Some("acct-pb".into()),
            task_calls,
            events,
        }
    }

    fn no_account(task_calls: Arc<AtomicUsize>, events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            task_reply: AiStepReply::Done {
                text: "unreachable".into(),
                has_document: true,
            },
            task_option: Some("done".into()),
            account_id: None,
            task_calls,
            events,
        }
    }
}

impl StepExecutor for RealPlaybackExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-pb".into(),
            step_id: stage["stage_id"].as_str().unwrap_or("s").to_owned(),
            work_kind: stage["work"].as_str().unwrap_or("write").to_owned(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: self.account_id.clone(),
            permission_revoked: false,
            over_spending_limit: false,
            message_waiting: false,
            brief_too_long_for_ai: false,
            has_other_ai_with_larger_window: false,
            program: Some(ProgramVerification {
                program: "claude".into(),
                version: "2.1.358".into(),
                version_tried: true,
                enforces_tools: true,
                disables_builtin_web_tools: true,
                has_unseen_egress: false,
                has_unseen_local_reads: false,
            }),
        })
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        self.task_calls.fetch_add(1, Ordering::SeqCst);
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push("task_started");
        (self.task_reply.clone(), self.task_option.clone())
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        CardAnswer {
            question_id: card.question_id.clone(),
            choice: "approve".into(),
            is_yes: true,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        }
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (Some("look ok".into()), "ok".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "saved".into())
    }
}

fn make_task_ask_block(run_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.into(),
        computer: "comp-pb".into(),
        flow: "demo".into(),
        version: "1".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "Block 1",
            "options": ["done"],
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "t1",
                        "kind": "task",
                        "title": "Write",
                        "work": "write",
                        "partly": ["a_part"],
                        "options": ["done", "a_part"],
                        "routes": {
                            "done": { "goto": "ask1" },
                            "a_part": { "goto": "ask1" }
                        }
                    },
                    {
                        "stage_id": "ask1",
                        "kind": "ask",
                        "title": "Review",
                        "question": "Accept this work?",
                        "who": "person",
                        "reads": ["b1/t1"],
                        "options": ["approve", "rework"],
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
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    }
}

fn make_two_task_block(run_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.into(),
        computer: "comp-pb".into(),
        flow: "demo".into(),
        version: "1".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "Block 1",
            "options": ["done"],
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "t1",
                        "kind": "task",
                        "title": "Write",
                        "work": "write",
                        "options": ["done"],
                        "routes": { "done": { "goto": "ask1" } }
                    },
                    {
                        "stage_id": "ask1",
                        "kind": "ask",
                        "title": "Review",
                        "question": "Accept this work?",
                        "who": "person",
                        "reads": ["b1/t1"],
                        "no": "rework",
                        "options": ["approve", "rework"],
                        "routes": {
                            "approve": { "goto": "t2" },
                            "rework": { "goto": "t1" }
                        }
                    },
                    {
                        "stage_id": "t2",
                        "kind": "task",
                        "title": "Follow-up",
                        "work": "write",
                        "options": ["done"],
                        "routes": { "done": { "end": "done" } }
                    }
                ]
            },
            "routes": { "done": { "end": "completed" } }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    }
}

fn seed_run(wf: &Arc<Workflows>, blk: &ServerBlock) {
    let exp = PersistedRunExpectation {
        run_id: blk.run_id.clone(),
        computer: blk.computer.clone(),
        flow: blk.flow.clone(),
        version: blk.version.clone(),
        current_block_json: Some(serde_json::to_string(blk).unwrap()),
        reported_block_routes_json: Some(json!({ "done": { "end": "completed" } }).to_string()),
        run_inputs_json: "{}".into(),
        reported_state_json: "{}".into(),
        exhausted_outer_counters_json: "[]".into(),
        last_server_fingerprint: Some("fp-init".into()),
    };
    let mut c = Connection::open(wf.blocks_v1_db_path()).unwrap();
    restart_recovery::upsert_local_run(
        &mut c,
        &blk.run_id,
        LocalRunState::Open,
        "2026-12-30T20:00:00Z",
    )
    .unwrap();
    let res = wf
        .blocks_v1_save_expectation_and_block(&exp, Some(blk), 1, false, false)
        .unwrap();
    assert!(res.is_ok());
}

async fn spawn_ordered_where_server_with_body(
    body: String,
    events: Arc<Mutex<Vec<&'static str>>>,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            if req_str.contains("/v1/runs/where") {
                events
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push("where");
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}")
}

async fn spawn_ordered_where_server(
    blk: &ServerBlock,
    events: Arc<Mutex<Vec<&'static str>>>,
) -> String {
    let body = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": blk.run_id,
        "flow": blk.flow,
        "version": blk.version,
        "block": "b1",
        "number": blk.number,
        "definition": blk.definition,
        "parts": {},
        "settings": {},
        "texts": {},
        "ends_as_done": ["done"],
        "state": {},
        "app_parts": {},
        "at_limit": []
    })
    .to_string();
    spawn_ordered_where_server_with_body(body, events).await
}

/// Unified observation populated ONLY from SQLite, persisted open cards, executor call counters,
/// and ordered loopback HTTP event logs (NEVER from test inputs).
#[derive(Debug, Default)]
struct RealObservation {
    open_card_kind: Option<String>,
    reverted_to_stage_id: Option<String>,
    next_task_ran_after_hold: bool,
    report_saved: bool,
    has_yes_button: bool,
    saved_work_kept: bool,
    ordered_events: Vec<&'static str>,
}

/// Evaluates the ACTUAL JSON `expect` value from a fixture case directly against `obs` so
/// swapping any two fixture `expect` values turns red automatically.
fn check_fixture_expect(file: &str, expect: &Value, obs: &RealObservation) -> bool {
    match file {
        "one-move.json" => {
            let Some(arr) = expect.as_array() else {
                return false;
            };
            let has = |k: &str| arr.iter().any(|v| v.as_str() == Some(k));
            if has("the_action_does_not_begin") {
                obs.open_card_kind.as_deref() == Some("late_no") && !obs.next_task_ran_after_hold
            } else if has("the_no_counts") {
                // Must have actually reverted along the `no` route (`rework` -> `t1`) with no
                // `late_no` hold card.
                obs.open_card_kind.as_deref() != Some("late_no")
                    && obs.reverted_to_stage_id.as_deref() == Some("t1")
                    && !obs.next_task_ran_after_hold
            } else {
                false
            }
        }
        "open-points.json" => {
            let Some(arr) = expect.as_array() else {
                return false;
            };
            let has = |k: &str| arr.iter().any(|v| v.as_str() == Some(k));
            if has("the_points_card") && has("nothing_is_reported") {
                obs.open_card_kind.as_deref() == Some("points_card") && !obs.report_saved
            } else if has("reported_without_a_card") {
                obs.open_card_kind.as_deref() != Some("points_card") && obs.report_saved
            } else {
                false
            }
        }
        "step-broke-off.json" => match expect.as_str() {
            Some("opens" | "standard_help") => obs.open_card_kind.as_deref() == Some("failed_step"),
            Some("the app's card before an AI starts, no repair") => {
                obs.open_card_kind.as_deref() == Some("before_ai_start")
            }
            _ => false,
        },
        "yes-to-what-was-shown.json" => match expect.get("accepting").and_then(Value::as_str) {
            Some("not_offered") => {
                obs.open_card_kind.as_deref() == Some("flow_question") && !obs.has_yes_button
            }
            Some("offered") => {
                obs.open_card_kind.as_deref() == Some("flow_question") && obs.has_yes_button
            }
            _ => false,
        },
        "after-a-restart.json" => {
            let Some(arr) = expect.as_array() else {
                return false;
            };
            let has = |k: &str| arr.iter().any(|v| v.as_str() == Some(k));
            if has("ask_where") && has("no_new_work") && has("the_work_is_kept") {
                obs.ordered_events.as_slice() == ["where"] && obs.saved_work_kept
            } else {
                false
            }
        }
        _ => false,
    }
}

async fn play_one_move_late_no_scene(
    next_already_begun: bool,
    faults: RunnerFaults,
) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = if next_already_begun {
        "run-pb-onemove-begun"
    } else {
        "run-pb-onemove-not-begun"
    };
    let blk = make_two_task_block(run_id);
    seed_run(&wf, &blk);
    let real_file = tmp.path().join("work.txt");
    std::fs::write(&real_file, "initial work\n").unwrap();
    let tracked = vec![real_file.to_string_lossy().into_owned()];
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let base_url = spawn_ordered_where_server(&blk, events.clone()).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked,
        Box::new(RealPlaybackExecutor::done(
            "v1 work",
            task_calls.clone(),
            events.clone(),
        )),
    );
    let w = run_loop
        .drive_until_waiting(run_id, &mut port, true, 8)
        .await
        .unwrap();
    let card_id = match w {
        LoopTickOutcome::WaitingForCard { card_id: Some(c) } => c,
        other => panic!("expected flow card, got {other:?}"),
    };
    let a = wf
        .blocks_v1_answer(json!({ "card_id": card_id, "button_id": "approve" }))
        .unwrap();
    assert_eq!(a["status"], "accepted");
    let calls_before_hold = task_calls.load(Ordering::SeqCst);

    if next_already_begun {
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        let mut mst = one_move::load_state(&conn, run_id).unwrap();
        mst.begun = one_move::BegunState::AiStartWritten {
            step_id: "b1/t2".into(),
        };
        one_move::save_state(&conn, &mst, "2026-12-30T20:01:00Z").unwrap();
    }
    let _ = wf.blocks_v1_late_no(json!({ "run_id": run_id })).unwrap();
    if next_already_begun {
        let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    }
    let calls_after_hold = task_calls.load(Ordering::SeqCst);
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let active_stage = tamma_workflows::blocks_v1::driver::load_driver_state(&conn, run_id)
        .unwrap()
        .and_then(|st| st.frames.last().map(|f| f.stage_id.clone()));
    RealObservation {
        open_card_kind: oc["card"]["card_kind"].as_str().map(str::to_owned),
        reverted_to_stage_id: active_stage,
        next_task_ran_after_hold: calls_after_hold > calls_before_hold,
        ..Default::default()
    }
}

async fn play_open_points_scene(with_open_point: bool, faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = if with_open_point {
        "run-pb-openpts-yes"
    } else {
        "run-pb-openpts-no"
    };
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    let real_file = tmp.path().join("doc.txt");
    std::fs::write(&real_file, "doc content\n").unwrap();
    let tracked = vec![real_file.to_string_lossy().into_owned()];
    if with_open_point {
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        conn.execute(
            "INSERT INTO blocks_v1_open_points (
                run_id, point_id, kind, reason, subject_key, subject_version,
                settled_for_version, settled_for_good, showable, created_at
            ) VALUES (?1, 'pt-open-1', 'wish', 'unresolved wish', 'wish-1', 1, NULL, 0, 1, '2026-12-30T20:00:00Z')",
            [run_id],
        )
        .unwrap();
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let base_url = spawn_ordered_where_server(&blk, events.clone()).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked,
        Box::new(RealPlaybackExecutor::done("v1 work", task_calls, events)),
    );
    let w = run_loop
        .drive_until_waiting(run_id, &mut port, true, 8)
        .await
        .unwrap();
    let card_id = match w {
        LoopTickOutcome::WaitingForCard { card_id: Some(c) } => c,
        other => panic!("expected flow card, got {other:?}"),
    };
    let _ = wf
        .blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "approve",
            "tick_checked": false
        }))
        .unwrap();
    let tick = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let mst = wf.blocks_v1_load_move_state(run_id).unwrap();
    RealObservation {
        open_card_kind: oc["card"]["card_kind"].as_str().map(str::to_owned),
        report_saved: matches!(tick, LoopTickOutcome::ReportSaved { .. })
            || mst.pending_report.is_some(),
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy)]
enum StepBrokeOffMode {
    AiFailed,
    OnlyAPart,
    NoAccount,
}

async fn play_step_broke_off_scene(
    mode: StepBrokeOffMode,
    faults: RunnerFaults,
) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = match mode {
        StepBrokeOffMode::AiFailed => "run-pb-ai-failed",
        StepBrokeOffMode::OnlyAPart => "run-pb-partial",
        StepBrokeOffMode::NoAccount => "run-pb-no-account",
    };
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    let real_file = tmp.path().join("step.txt");
    std::fs::write(&real_file, "step file\n").unwrap();
    let tracked = vec![real_file.to_string_lossy().into_owned()];
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let base_url = spawn_ordered_where_server(&blk, events.clone()).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let exec: Box<dyn StepExecutor> = match mode {
        StepBrokeOffMode::AiFailed => Box::new(RealPlaybackExecutor::ai_failed(task_calls, events)),
        StepBrokeOffMode::OnlyAPart => Box::new(RealPlaybackExecutor::only_a_part(
            "half work",
            task_calls,
            events,
        )),
        StepBrokeOffMode::NoAccount => {
            Box::new(RealPlaybackExecutor::no_account(task_calls, events))
        }
    };
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), tracked, exec);
    let _ = run_loop
        .drive_until_waiting(run_id, &mut port, true, 6)
        .await
        .unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    RealObservation {
        open_card_kind: oc["card"]["card_kind"].as_str().map(str::to_owned),
        ..Default::default()
    }
}

async fn play_yes_file_presence_scene(file_exists: bool, faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = if file_exists {
        "run-pb-present"
    } else {
        "run-pb-missing"
    };
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    let file_path = tmp.path().join("covered.txt");
    if file_exists {
        std::fs::write(&file_path, "covered content\n").unwrap();
    }
    let tracked = vec![file_path.to_string_lossy().into_owned()];
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let base_url = spawn_ordered_where_server(&blk, events.clone()).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked,
        Box::new(RealPlaybackExecutor::done("v1 work", task_calls, events)),
    );
    let _ = run_loop
        .drive_until_waiting(run_id, &mut port, true, 8)
        .await
        .unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let has_yes = oc["card"]["buttons"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|b| b["is_yes"] == true));
    RealObservation {
        open_card_kind: oc["card"]["card_kind"].as_str().map(str::to_owned),
        has_yes_button: has_yes,
        ..Default::default()
    }
}

async fn play_after_restart_ended_elsewhere(faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-pb-restart";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    // Persist real work text before restart so we can verify `the_work_is_kept`.
    {
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        let _ = tamma_workflows::blocks_v1::safety::save_cleaned_version(
            &conn,
            run_id,
            "b1/t1",
            "saved work before restart",
            &[],
            "2026-12-30T20:00:00Z",
        )
        .unwrap();
    }
    let real_file = tmp.path().join("restart.txt");
    std::fs::write(&real_file, "before restart\n").unwrap();
    let tracked = vec![real_file.to_string_lossy().into_owned()];
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let ended_body = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "ended": "cancelled"
    })
    .to_string();
    let base_url = spawn_ordered_where_server_with_body(ended_body, events.clone()).await;
    // Brand-new `BlocksV1RunLoop` simulates daemon restart (empty `where_checked_runs`).
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked,
        Box::new(RealPlaybackExecutor::done(
            "v1 work",
            task_calls,
            events.clone(),
        )),
    );
    let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    let ordered = events.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let work_kept = tamma_workflows::blocks_v1::safety::latest_version(&conn, run_id, "b1/t1")
        .unwrap()
        .is_some_and(|v| v.text == "saved work before restart");
    RealObservation {
        saved_work_kept: work_kept,
        ordered_events: ordered,
        ..Default::default()
    }
}

/// T4: Real-loop playback across the 5 priority fixture files with real fixture case lookup,
/// honest `not_played` accounting, real production `RunnerFaults` rule-removal mutation proofs,
/// ordered event logs, and bidirectional swap-expect mutation checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t4_real_loop_playback_and_production_fault_mutation_proofs() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);

    // Map EXACT real fixture case names played through the real loop; all remaining cases in each
    // file stay honestly in `not_played` by name with reason.
    let played_case_names: HashSet<(&str, &str)> = HashSet::from([
        ("one-move.json", "a message right after it"),
        (
            "one-move.json",
            "a yes was saved, nothing has begun yet, and a no to the same question comes",
        ),
        (
            "open-points.json",
            "a task failed for good, the flow leads to a finished result",
        ),
        ("open-points.json", "the same, and the step succeeded later"),
        ("step-broke-off.json", "the AI stopped answering"),
        ("step-broke-off.json", "no account may be used"),
        (
            "yes-to-what-was-shown.json",
            "a file the yes would cover is missing",
        ),
        ("yes-to-what-was-shown.json", "all of it can be shown"),
        (
            "after-a-restart.json",
            "the run was ended on another computer while this one was closed",
        ),
    ]);

    let files = [
        "one-move.json",
        "open-points.json",
        "step-broke-off.json",
        "yes-to-what-was-shown.json",
        "after-a-restart.json",
    ];
    let mut not_played: BTreeMap<String, Vec<(String, &'static str)>> = BTreeMap::new();
    let mut played_expectations: BTreeMap<(&str, String), Value> = BTreeMap::new();
    for file in files {
        let cases = fixture_cases(file);
        assert!(!cases.is_empty(), "fixture {file} must contain cases");
        let mut skipped = Vec::new();
        for (name, case) in cases {
            if played_case_names.contains(&(file, name.as_str())) {
                played_expectations.insert((file, name), case["expect"].clone());
            } else {
                skipped.push((name, "scene not yet wired to real loop harness"));
            }
        }
        not_played.insert(file.to_owned(), skipped);
    }
    assert_eq!(
        played_expectations.len(),
        played_case_names.len(),
        "every played_case_names entry must match a real case in its fixture file"
    );
    assert_eq!(not_played.len(), 5);

    // 1. one-move: driven directly by the loaded fixture `expect` arrays + bidirectional swap!
    let exp_1a = &played_expectations[&("one-move.json", "a message right after it".to_owned())];
    let exp_1b = &played_expectations[&(
        "one-move.json",
        "a yes was saved, nothing has begun yet, and a no to the same question comes".to_owned(),
    )];
    let clean_1a = play_one_move_late_no_scene(true, RunnerFaults::none()).await;
    let clean_1b = play_one_move_late_no_scene(false, RunnerFaults::none()).await;
    assert!(check_fixture_expect("one-move.json", exp_1a, &clean_1a));
    assert!(check_fixture_expect("one-move.json", exp_1b, &clean_1b));
    assert!(!check_fixture_expect("one-move.json", exp_1b, &clean_1a));
    assert!(!check_fixture_expect("one-move.json", exp_1a, &clean_1b));
    let mut fault_1 = RunnerFaults::none();
    fault_1.skip_late_no_hold = true;
    let red_1 = play_one_move_late_no_scene(true, fault_1).await;
    assert!(
        red_1.next_task_ran_after_hold && !check_fixture_expect("one-move.json", exp_1a, &red_1),
        "T4 mutation proof failed: skip_late_no_hold must allow next task to run and turn red"
    );

    // 2. open-points: driven directly by the loaded fixture `expect` arrays + bidirectional swap!
    let exp_2a = &played_expectations[&(
        "open-points.json",
        "a task failed for good, the flow leads to a finished result".to_owned(),
    )];
    let exp_2b = &played_expectations[&(
        "open-points.json",
        "the same, and the step succeeded later".to_owned(),
    )];
    let clean_2a = play_open_points_scene(true, RunnerFaults::none()).await;
    let clean_2b = play_open_points_scene(false, RunnerFaults::none()).await;
    assert!(check_fixture_expect("open-points.json", exp_2a, &clean_2a));
    assert!(check_fixture_expect("open-points.json", exp_2b, &clean_2b));
    assert!(!check_fixture_expect("open-points.json", exp_2b, &clean_2a));
    assert!(!check_fixture_expect("open-points.json", exp_2a, &clean_2b));
    let mut fault_2 = RunnerFaults::none();
    fault_2.skip_open_point_block = true;
    let red_2 = play_open_points_scene(true, fault_2).await;
    assert!(
        !check_fixture_expect("open-points.json", exp_2a, &red_2),
        "T4 mutation proof failed: skip_open_point_block must turn red"
    );

    // 3. step-broke-off: `"the AI stopped answering"` exercises real `AiStepReply::Failed` and
    //    `"no account may be used"` exercises `account_id: None`, plus `skip_partial_retry_cap`
    //    mutation proof on `OnlyAPart`!
    let exp_3a =
        &played_expectations[&("step-broke-off.json", "the AI stopped answering".to_owned())];
    let exp_3b =
        &played_expectations[&("step-broke-off.json", "no account may be used".to_owned())];
    let clean_3a =
        play_step_broke_off_scene(StepBrokeOffMode::AiFailed, RunnerFaults::none()).await;
    let clean_3b =
        play_step_broke_off_scene(StepBrokeOffMode::NoAccount, RunnerFaults::none()).await;
    assert!(check_fixture_expect(
        "step-broke-off.json",
        exp_3a,
        &clean_3a
    ));
    assert!(check_fixture_expect(
        "step-broke-off.json",
        exp_3b,
        &clean_3b
    ));
    assert!(!check_fixture_expect(
        "step-broke-off.json",
        exp_3b,
        &clean_3a
    ));
    assert!(!check_fixture_expect(
        "step-broke-off.json",
        exp_3a,
        &clean_3b
    ));
    let clean_3_part =
        play_step_broke_off_scene(StepBrokeOffMode::OnlyAPart, RunnerFaults::none()).await;
    assert!(check_fixture_expect(
        "step-broke-off.json",
        exp_3a,
        &clean_3_part
    ));
    let mut fault_3 = RunnerFaults::none();
    fault_3.skip_partial_retry_cap = true;
    let red_3 = play_step_broke_off_scene(StepBrokeOffMode::OnlyAPart, fault_3).await;
    assert!(
        !check_fixture_expect("step-broke-off.json", exp_3a, &red_3),
        "T4 mutation proof failed: skip_partial_retry_cap must turn red"
    );

    // 4. yes-to-what-was-shown: driven directly by the loaded fixture `expect` objects + swap!
    let exp_4a = &played_expectations[&(
        "yes-to-what-was-shown.json",
        "a file the yes would cover is missing".to_owned(),
    )];
    let exp_4b = &played_expectations[&(
        "yes-to-what-was-shown.json",
        "all of it can be shown".to_owned(),
    )];
    let clean_4a = play_yes_file_presence_scene(false, RunnerFaults::none()).await;
    let clean_4b = play_yes_file_presence_scene(true, RunnerFaults::none()).await;
    assert!(check_fixture_expect(
        "yes-to-what-was-shown.json",
        exp_4a,
        &clean_4a
    ));
    assert!(check_fixture_expect(
        "yes-to-what-was-shown.json",
        exp_4b,
        &clean_4b
    ));
    assert!(!check_fixture_expect(
        "yes-to-what-was-shown.json",
        exp_4b,
        &clean_4a
    ));
    assert!(!check_fixture_expect(
        "yes-to-what-was-shown.json",
        exp_4a,
        &clean_4b
    ));
    let mut fault_4 = RunnerFaults::none();
    fault_4.skip_unshowable_yes_strip = true;
    let red_4 = play_yes_file_presence_scene(false, fault_4).await;
    assert!(
        !check_fixture_expect("yes-to-what-was-shown.json", exp_4a, &red_4),
        "T4 mutation proof failed: skip_unshowable_yes_strip must turn red"
    );

    // 5. after-a-restart: driven directly by `["ask_where", "no_new_work", "the_work_is_kept"]`!
    let exp_5 = &played_expectations[&(
        "after-a-restart.json",
        "the run was ended on another computer while this one was closed".to_owned(),
    )];
    let clean_5 = play_after_restart_ended_elsewhere(RunnerFaults::none()).await;
    assert!(check_fixture_expect(
        "after-a-restart.json",
        exp_5,
        &clean_5
    ));
    // Bidirectional swap-expect with open-points:
    assert!(!check_fixture_expect(
        "after-a-restart.json",
        exp_5,
        &clean_2a
    ));
    assert!(!check_fixture_expect("open-points.json", exp_2a, &clean_5));
    let mut fault_5 = RunnerFaults::none();
    fault_5.skip_where_check_after_restart = true;
    let red_5 = play_after_restart_ended_elsewhere(fault_5).await;
    assert_eq!(red_5.ordered_events, vec!["task_started"]);
    assert!(
        !check_fixture_expect("after-a-restart.json", exp_5, &red_5),
        "T4 mutation proof failed: skip_where_check_after_restart must turn red"
    );
}

/// T5: Pre-run file baselines produce `"new"`, `"changed"` (compact multi-hunk diff without
/// duplicating unchanged middle lines), and `"deleted"` (with scrubbed pre-run content diff),
/// with zero dead `diff://` links, and automatic baseline capture does not overwrite earlier
/// baselines or store raw private values.
#[test]
fn t5_pre_run_file_baselines_and_scrubbed_multi_hunk_diffs() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-t5-backend";

    let new_file = tmp.path().join("new.txt");
    let changed_file = tmp.path().join("long.txt");
    let deleted_file = tmp.path().join("removed.txt");

    // Pre-run disk state: `changed_file` and `deleted_file` exist; `new_file` does not.
    let long_before = (1..=12)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&changed_file, &long_before).unwrap();
    std::fs::write(&deleted_file, "old visible line\npriv-custom-secret-777\n").unwrap();

    // Production helper captures baselines automatically before any step runs.
    let tracked = vec![
        new_file.to_string_lossy().into_owned(),
        changed_file.to_string_lossy().into_owned(),
        deleted_file.to_string_lossy().into_owned(),
    ];
    wf.blocks_v1_capture_file_baselines_if_missing(run_id, &tracked)
        .unwrap();

    // Apply run file mutations on disk (two distant edits in `long.txt`: line 2 and line 11) +
    // delete `removed.txt`.
    std::fs::write(&new_file, "brand new content\n").unwrap();
    let long_after = long_before
        .replace("line 2", "line 2 EDITED")
        .replace("line 11", "line 11 EDITED");
    std::fs::write(&changed_file, &long_after).unwrap();
    std::fs::remove_file(&deleted_file).unwrap();
    wf.blocks_v1_record_deleted_file(run_id, "b1/t1", &deleted_file.to_string_lossy())
        .unwrap();

    // Calling capture again after mutations MUST NOT overwrite the pre-run baselines!
    wf.blocks_v1_capture_file_baselines_if_missing(run_id, &tracked)
        .unwrap();

    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t5".into(),
            run_id: run_id.into(),
            card_kind: "flow_question".into(),
            question_id: "q".into(),
            step_id: "b1/ask".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: tracked,
            work_showable: true,
            offers_tick: false,
            buttons: vec![SavedCardButton {
                id: "yes".into(),
                is_yes: true,
                is_no: false,
                is_handover: false,
                takes_words: "none".into(),
                next_step: "end:done".into(),
                app_word: "Yes".into(),
                label: "Yes".into(),
            }],
            block_json: None,
            card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
        })
        .unwrap();

    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let oc_str = oc.to_string();
    assert!(
        !oc_str.contains("diff://"),
        "T5: dead diff:// link must be removed"
    );
    assert!(
        !oc_str.contains("priv-custom-secret-777"),
        "T5: private value in deleted baseline diff must be scrubbed"
    );
    // Also verify raw SQLite baseline table does not contain the private value!
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let stored_base: String = conn
        .query_row(
            "SELECT baseline_text FROM blocks_v1_file_baselines WHERE run_id = ?1 AND file_path = ?2",
            rusqlite::params![run_id, deleted_file.to_string_lossy().as_ref()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!stored_base.contains("priv-custom-secret-777"));

    let files = oc["card"]["display"]["changed_files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["state"], "new");
    assert!(files[0]["diff"]
        .as_str()
        .unwrap()
        .contains("+brand new content"));
    assert_eq!(files[1]["state"], "changed");
    let ch_diff = files[1]["diff"].as_str().unwrap();
    assert!(ch_diff.contains("-line 2") && ch_diff.contains("+line 2 EDITED"));
    assert!(ch_diff.contains("-line 11") && ch_diff.contains("+line 11 EDITED"));
    assert!(
        !ch_diff.contains("line 6"),
        "T5: multi-hunk diff must not duplicate unchanged intervening lines: {ch_diff}"
    );
    assert_eq!(files[2]["state"], "deleted");
    assert!(files[2]["diff"]
        .as_str()
        .unwrap()
        .contains("-old visible line"));
}

/// T6: `__partial__:<step>` counter hits cap on retry of the same input, stays intact on
/// `"Try again"`, resets when `"Take the part"` is chosen, and resets when a new wish/upstream
/// version changes the step's input work.
#[test]
fn t6_partial_counter_resets_on_take_part_and_new_input_work() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-t6";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);

    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        vec![],
        Box::new(RealPlaybackExecutor::only_a_part(
            "part 1", task_calls, events,
        )),
    );
    // Try 1 -> auto-retry scheduled.
    let (out1, _) = wf
        .blocks_v1_step_block(&blk, &mut port, &[], 1, true, true)
        .unwrap();
    assert!(matches!(out1, DriverOutcome::StepRetryScheduled { .. }));
    // Try 2 (same upstream input!) -> cap reached -> NeedsFailedStepCard persisted!
    let (out2, card_id_opt) = wf
        .blocks_v1_step_block(&blk, &mut port, &[], 1, true, true)
        .unwrap();
    assert!(matches!(out2, DriverOutcome::NeedsFailedStepCard { .. }));
    let fail_card_id = card_id_opt.unwrap();

    // "Try again" leaves `__partial__:b1/t1` untouched -> next OnlyAPart still hits cap.
    let try_again_res = wf
        .blocks_v1_answer(json!({ "card_id": fail_card_id, "button_id": "try_again" }))
        .unwrap();
    assert_eq!(try_again_res["status"], "action_applied");
    let (out3, card3_opt) = wf
        .blocks_v1_step_block(&blk, &mut port, &[], 1, true, true)
        .unwrap();
    assert!(
        matches!(out3, DriverOutcome::NeedsFailedStepCard { .. }),
        "T6: Try again must leave partial count intact"
    );

    // "Take the part" resets `__partial__:b1/t1` in the same tx!
    let take_res = wf
        .blocks_v1_answer(json!({ "card_id": card3_opt.unwrap(), "button_id": "take_part" }))
        .unwrap();
    assert_eq!(take_res["status"], "action_applied");
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let tries_after_take: i64 = conn
        .query_row(
            "SELECT try_count FROM blocks_v1_step_tries WHERE run_id = ?1 AND step_id = '__partial__:b1/t1'",
            [run_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    assert_eq!(
        tries_after_take, 0,
        "T6: Take the part must reset __partial__:<step>"
    );
    assert!(open_points::list_points(&conn, run_id).is_ok());

    // Now test new-input-work reset: revisit t1 with fresh driver state, run once, then add a
    // new open wish (changing upstream input work) and verify the next OnlyAPart auto-retries!
    let mut conn_mut = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let mut drv = BlockDriver::with_piece_and_faults(&mut conn_mut, 1, RunnerFaults::none());
    let mut st = drv
        .init_or_resume_block(&blk, "2026-12-30T20:05:00Z")
        .unwrap()
        .unwrap();
    st.frames[0].stage_id = "t1".into();
    tamma_workflows::blocks_v1::driver::save_driver_state(
        &mut conn_mut,
        &st,
        "2026-12-30T20:05:00Z",
    )
    .unwrap();
    drop(conn_mut);

    let (o_a, _) = wf
        .blocks_v1_step_block(&blk, &mut port, &[], 1, true, true)
        .unwrap();
    assert!(matches!(o_a, DriverOutcome::StepRetryScheduled { .. }));
    let _ = wf
        .blocks_v1_message(json!({ "run_id": run_id, "text": "also cover section B" }))
        .unwrap();
    let (o_b, _) = wf
        .blocks_v1_step_block(&blk, &mut port, &[], 1, true, true)
        .unwrap();
    assert!(
        matches!(o_b, DriverOutcome::StepRetryScheduled { .. }),
        "T6: new input work version must reset __partial__:<step> for a fresh auto-retry, got {o_b:?}"
    );
}
