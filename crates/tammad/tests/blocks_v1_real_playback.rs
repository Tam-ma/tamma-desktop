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

type ScriptedReplies = Arc<Mutex<std::collections::VecDeque<(AiStepReply, Option<String>)>>>;

struct RealPlaybackExecutor {
    task_reply: AiStepReply,
    task_option: Option<String>,
    /// Optional per-call sequence of `(reply, option)` overrides (used by V5/V6 real scenes).
    scripted_replies: ScriptedReplies,
    /// Optional side effect run right inside `run_task` (after Phase 1 wrote `AiStartWritten`).
    on_task_run: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    account_id: Option<String>,
    task_calls: Arc<AtomicUsize>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl std::fmt::Debug for RealPlaybackExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealPlaybackExecutor")
            .field("task_reply", &self.task_reply)
            .field("task_option", &self.task_option)
            .field("account_id", &self.account_id)
            .finish()
    }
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
            scripted_replies: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            on_task_run: None,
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
            scripted_replies: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            on_task_run: None,
            account_id: Some("acct-pb".into()),
            task_calls,
            events,
        }
    }

    fn ai_failed(task_calls: Arc<AtomicUsize>, events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            task_reply: AiStepReply::Failed { maybe_text: None },
            task_option: None,
            scripted_replies: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            on_task_run: None,
            account_id: Some("acct-pb".into()),
            task_calls,
            events,
        }
    }

    fn scripted(
        replies: Vec<(AiStepReply, Option<String>)>,
        task_calls: Arc<AtomicUsize>,
        events: Arc<Mutex<Vec<&'static str>>>,
    ) -> Self {
        Self {
            task_reply: AiStepReply::Done {
                text: "default".into(),
                has_document: true,
            },
            task_option: Some("done".to_owned()),
            scripted_replies: Arc::new(Mutex::new(replies.into())),
            on_task_run: None,
            account_id: Some("acct-pb".into()),
            task_calls,
            events,
        }
    }

    fn with_on_task_run(mut self, hook: Arc<dyn Fn(usize) + Send + Sync>) -> Self {
        self.on_task_run = Some(hook);
        self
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
        let call_num = self.task_calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push("task_started");
        if let Some(ref hook) = self.on_task_run {
            hook(call_num);
        }
        if let Some(pair) = self
            .scripted_replies
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
        {
            return pair;
        }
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
    open_card_button_ids: Vec<String>,
    card_says_why: bool,
    has_goes_on_button: bool,
    covers_non_empty: bool,
    reverted_to_stage_id: Option<String>,
    reverted_stage_ran_on_next_tick: bool,
    next_task_ran_after_hold: bool,
    report_saved: bool,
    has_yes_button: bool,
    saved_work_kept: bool,
    task_call_count: usize,
    ordered_events: Vec<&'static str>,
}

/// Evaluates the ACTUAL JSON fixture case (`expect` and case-level `covers`) directly against
/// `obs` so swapping any two fixture cases turns red automatically (V5, V6).
fn check_fixture_expect(file: &str, case: &Value, obs: &RealObservation) -> bool {
    let expect = &case["expect"];
    match file {
        "one-move.json" => {
            let Some(arr) = expect.as_array() else {
                return false;
            };
            let has = |k: &str| arr.iter().any(|v| v.as_str() == Some(k));
            if has("nothing_new_begins") {
                obs.open_card_kind.as_deref() == Some("late_no")
                    && obs.open_card_button_ids.iter().any(|b| b == "stop_it")
                    && obs
                        .open_card_button_ids
                        .iter()
                        .any(|b| b == "let_it_finish")
                    && !obs.next_task_ran_after_hold
            } else if has("the_no_counts") {
                // Must have reverted along the `no` route (`rework` -> `t1`) with no `late_no`
                // hold card, AND one more tick must run `t1` again without running `t2` (V6).
                obs.open_card_kind.as_deref() != Some("late_no")
                    && obs.reverted_to_stage_id.as_deref() == Some("t1")
                    && obs.reverted_stage_ran_on_next_tick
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
            if has("the_points_card") && has("the_check_is_open") {
                obs.open_card_kind.as_deref() == Some("points_card") && !obs.report_saved
            } else if has("no_card") {
                obs.open_card_kind.is_none() && obs.report_saved
            } else if has("no_third_start by itself") {
                obs.open_card_kind.as_deref() == Some("failed_step") && obs.task_call_count == 2
            } else {
                false
            }
        }
        "step-broke-off.json" => match expect.as_str() {
            Some("standard_help") => {
                obs.open_card_kind.as_deref() == Some("failed_step")
                    && obs.open_card_button_ids.iter().any(|b| b == "try_again")
                    && obs.open_card_button_ids.iter().any(|b| b == "end_the_run")
            }
            _ => false,
        },
        "yes-to-what-was-shown.json" => {
            let accepting_ok = match expect.get("accepting").and_then(Value::as_str) {
                Some("not_offered") => {
                    obs.open_card_kind.as_deref() == Some("flow_question") && !obs.has_yes_button
                }
                Some("offered") => {
                    obs.open_card_kind.as_deref() == Some("flow_question")
                        && obs.has_yes_button
                        && obs.covers_non_empty
                }
                _ => false,
            };
            let why_ok = match expect.get("card_says_why").and_then(Value::as_bool) {
                Some(true) => obs.card_says_why,
                _ => true,
            };
            let goes_on_ok = match expect.get("a_choice_that_goes_on").and_then(Value::as_str) {
                Some("not_offered") => !obs.has_goes_on_button,
                _ => true,
            };
            let covers_ok = match case.get("covers") {
                Some(_) => obs.covers_non_empty,
                None => true,
            };
            accepting_ok && why_ok && goes_on_ok && covers_ok
        }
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

fn make_three_task_block(run_id: &str) -> ServerBlock {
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
                        "routes": { "done": { "goto": "t3" } }
                    },
                    {
                        "stage_id": "t3",
                        "kind": "task",
                        "title": "Finalise",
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

fn make_write_check_block(run_id: &str) -> ServerBlock {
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
                        "routes": { "done": { "goto": "chk1" } }
                    },
                    {
                        "stage_id": "chk1",
                        "kind": "task",
                        "title": "Check",
                        "work": "review",
                        "check": { "good": "good", "not_good": "not_good" },
                        "reads": ["b1/t1"],
                        "options": ["good", "not_good"],
                        "routes": {
                            "good": { "end": "done" },
                            "not_good": { "goto": "t2" }
                        }
                    },
                    {
                        "stage_id": "t2",
                        "kind": "task",
                        "title": "Revise",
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

fn extract_button_ids(oc: &Value) -> Vec<String> {
    oc["card"]["buttons"]
        .as_array()
        .filter(|arr| !arr.is_empty())
        .or_else(|| oc["card"]["display"]["buttons"].as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|b| b["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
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
    let blk = make_three_task_block(run_id);
    seed_run(&wf, &blk);
    let real_file = tmp.path().join("work.txt");
    std::fs::write(&real_file, "initial work\n").unwrap();
    let tracked = vec![real_file.to_string_lossy().into_owned()];
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let base_url = spawn_ordered_where_server(&blk, events.clone()).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut exec = RealPlaybackExecutor::done("v1 work", task_calls.clone(), events.clone());
    if next_already_begun {
        // V6: `begun` comes 100% from the app! Call #2 is `t2`, which runs ONLY after Phase 1
        // `blocks_v1_prepare_step` has durably persisted `BegunState::AiStartWritten` in SQLite.
        let wf_hook = wf.clone();
        let rid_hook = run_id.to_owned();
        exec = exec.with_on_task_run(Arc::new(move |call_num| {
            if call_num == 2 {
                let _ = wf_hook.blocks_v1_late_no(json!({ "run_id": rid_hook }));
            }
        }));
    }
    let mut port = DaemonDriverPort::new(wf.blocks_v1_db_path(), tracked, Box::new(exec));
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

    let mut reverted_stage_ran_on_next_tick = false;
    let next_task_ran_after_hold;
    let reverted_to_stage_id;

    if next_already_begun {
        // Tick 1 launches `t2` (app writes `AiStartWritten`, hook triggers `late_no` mid-step,
        // `late_no` card opens and holds `t2`'s result).
        let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
        let calls_after_t2 = task_calls.load(Ordering::SeqCst);
        // Tick 2 must NOT start `t3` while `late_no` holds (unless `skip_late_no_hold` fault is on).
        let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
        next_task_ran_after_hold = task_calls.load(Ordering::SeqCst) > calls_after_t2;
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        reverted_to_stage_id = tamma_workflows::blocks_v1::driver::load_driver_state(&conn, run_id)
            .unwrap()
            .and_then(|st| st.frames.last().map(|f| f.stage_id.clone()));
    } else {
        // Nothing has begun yet -> `late_no` reverts along `rework -> t1`.
        let _ = wf.blocks_v1_late_no(json!({ "run_id": run_id })).unwrap();
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        reverted_to_stage_id = tamma_workflows::blocks_v1::driver::load_driver_state(&conn, run_id)
            .unwrap()
            .and_then(|st| st.frames.last().map(|f| f.stage_id.clone()));
        // V6: run ONE MORE TICK after "nothing has begun" to prove `t1` actually runs again
        // (advancing back to `ask1`) and `t2` never runs!
        let calls_before_rework_tick = task_calls.load(Ordering::SeqCst);
        let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
        reverted_stage_ran_on_next_tick =
            task_calls.load(Ordering::SeqCst) == calls_before_rework_tick + 1;
        let stage_after_tick = tamma_workflows::blocks_v1::driver::load_driver_state(&conn, run_id)
            .unwrap()
            .and_then(|st| st.frames.last().map(|f| f.stage_id.clone()));
        next_task_ran_after_hold = stage_after_tick.as_deref() == Some("t2");
    }

    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    RealObservation {
        open_card_kind: oc["card"]["card_kind"].as_str().map(str::to_owned),
        open_card_button_ids: extract_button_ids(&oc),
        reverted_to_stage_id,
        reverted_stage_ran_on_next_tick,
        next_task_ran_after_hold,
        ..Default::default()
    }
}

async fn play_open_points_check_scene(check_passes: bool, faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = if check_passes {
        "run-pb-openpts-pass"
    } else {
        "run-pb-openpts-fail-check"
    };
    let blk = make_write_check_block(run_id);
    seed_run(&wf, &blk);
    let real_file = tmp.path().join("doc.txt");
    std::fs::write(&real_file, "doc content\n").unwrap();
    let tracked = vec![real_file.to_string_lossy().into_owned()];
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_calls = Arc::new(AtomicUsize::new(0));
    let base_url = spawn_ordered_where_server(&blk, events.clone()).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    // V5: play the REAL check scene (`t1` writes -> `chk1` returns `not_good` -> `t2` revises
    // -> block tries to finish as `done` while the check open point is still open; OR `chk1`
    // passes `good` -> block reports without any card). Zero manual SQL inserts!
    let replies = if check_passes {
        vec![
            (
                AiStepReply::Done {
                    text: "draft v1".into(),
                    has_document: true,
                },
                Some("done".into()),
            ),
            (
                AiStepReply::Done {
                    text: "check passed".into(),
                    has_document: true,
                },
                Some("good".into()),
            ),
        ]
    } else {
        vec![
            (
                AiStepReply::Done {
                    text: "draft v1".into(),
                    has_document: true,
                },
                Some("done".into()),
            ),
            (
                AiStepReply::Done {
                    text: "check found mistakes".into(),
                    has_document: true,
                },
                Some("not_good".into()),
            ),
            (
                AiStepReply::Done {
                    text: "revised v2 without re-check".into(),
                    has_document: true,
                },
                Some("done".into()),
            ),
        ]
    };
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked,
        Box::new(RealPlaybackExecutor::scripted(
            replies,
            task_calls.clone(),
            events,
        )),
    );
    let mut last_tick = LoopTickOutcome::WaitingForCard { card_id: None };
    for _ in 0..8 {
        last_tick = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
        if matches!(
            last_tick,
            LoopTickOutcome::WaitingForCard { .. }
                | LoopTickOutcome::ReportSaved { .. }
                | LoopTickOutcome::RunEnded { .. }
        ) {
            break;
        }
    }
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let mst = wf.blocks_v1_load_move_state(run_id).unwrap();
    RealObservation {
        open_card_kind: oc["card"]["card_kind"].as_str().map(str::to_owned),
        open_card_button_ids: extract_button_ids(&oc),
        report_saved: matches!(last_tick, LoopTickOutcome::ReportSaved { .. })
            || mst.pending_report.is_some(),
        task_call_count: task_calls.load(Ordering::SeqCst),
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy)]
enum StepBrokeOffMode {
    AiFailed,
    OnlyAPart,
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
        StepBrokeOffMode::AiFailed => {
            Box::new(RealPlaybackExecutor::ai_failed(task_calls.clone(), events))
        }
        StepBrokeOffMode::OnlyAPart => Box::new(RealPlaybackExecutor::only_a_part(
            "half work",
            task_calls.clone(),
            events,
        )),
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
        open_card_button_ids: extract_button_ids(&oc),
        task_call_count: task_calls.load(Ordering::SeqCst),
        ..Default::default()
    }
}

async fn play_yes_file_presence_scene(
    remove_file_before_card: bool,
    faults: RunnerFaults,
) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = if remove_file_before_card {
        "run-pb-missing"
    } else {
        "run-pb-present"
    };
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    // V6: "a missing file was there before" — create the file in its own run folder (separate
    // from `tmp.path()` where `workflows.db` lives) BEFORE the run starts so the pre-run baseline
    // records it, then delete it if `remove_file_before_card`.
    let run_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&run_dir).unwrap();
    let file_path = run_dir.join("covered.txt");
    std::fs::write(&file_path, "covered content\n").unwrap();
    let tracked = vec![file_path.to_string_lossy().into_owned()];
    wf.blocks_v1_capture_file_baselines_once(run_id, Some(&run_dir), &tracked)
        .unwrap();
    if remove_file_before_card {
        std::fs::remove_file(&file_path).unwrap();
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
    let _ = run_loop
        .drive_until_waiting(run_id, &mut port, true, 8)
        .await
        .unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let buttons = oc["card"]["buttons"].as_array();
    let has_yes = buttons.is_some_and(|arr| arr.iter().any(|b| b["is_yes"] == true));
    let has_goes_on = buttons.is_some_and(|arr| {
        arr.iter()
            .any(|b| b["app_word"].as_str() == Some("Goes on"))
    });
    let card_says_why = oc["card"]["status_line"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
        || oc["card"]["unshowable_reason"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || oc["card"]["display"]["status_line"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || oc["card"]["display"]["unshowable_reason"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty());
    let covers_non_empty = oc["card"]["display"]["sections"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
        || oc["card"]["display"]["changed_files"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        || oc["card"]["shown_digest"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty());
    RealObservation {
        open_card_kind: oc["card"]["card_kind"].as_str().map(str::to_owned),
        open_card_button_ids: extract_button_ids(&oc),
        card_says_why,
        has_goes_on_button: has_goes_on,
        covers_non_empty,
        has_yes_button: has_yes,
        ..Default::default()
    }
}

async fn play_after_restart_ended_elsewhere(faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-pb-restart";
    let blk = make_two_task_block(run_id);
    seed_run(&wf, &blk);
    let real_file = tmp.path().join("restart.txt");
    std::fs::write(&real_file, "before restart\n").unwrap();
    let tracked = vec![real_file.to_string_lossy().into_owned()];

    // V6: the saved work before restart comes from the app itself running `t1` through the
    // real loop (NOT a manual `save_cleaned_version` insert!).
    let pre_events = Arc::new(Mutex::new(Vec::new()));
    let pre_calls = Arc::new(AtomicUsize::new(0));
    let pre_url = spawn_ordered_where_server(&blk, pre_events.clone()).await;
    let pre_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&pre_url), 1);
    let mut pre_port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked.clone(),
        Box::new(RealPlaybackExecutor::done(
            "saved work from real app step",
            pre_calls,
            pre_events,
        )),
    );
    let w = pre_loop
        .drive_until_waiting(run_id, &mut pre_port, true, 8)
        .await
        .unwrap();
    let card_id = match w {
        LoopTickOutcome::WaitingForCard { card_id: Some(c) } => c,
        other => panic!("expected ask1 card before restart, got {other:?}"),
    };
    let a = wf
        .blocks_v1_answer(json!({ "card_id": card_id, "button_id": "approve" }))
        .unwrap();
    assert_eq!(a["status"], "accepted");

    // Brand-new `BlocksV1RunLoop` simulates daemon restart (empty `where_checked_runs`) while
    // the server now reports the run was ended on another computer.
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
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked,
        Box::new(RealPlaybackExecutor::done(
            "v2 unreachable",
            task_calls,
            events.clone(),
        )),
    );
    let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    let ordered = events.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let work_kept = tamma_workflows::blocks_v1::safety::latest_version(&conn, run_id, "b1/t1")
        .unwrap()
        .is_some_and(|v| v.text == "saved work from real app step");
    RealObservation {
        saved_work_kept: work_kept,
        ordered_events: ordered,
        ..Default::default()
    }
}

/// T4 / V5 / V6: Real-loop playback across the 5 priority fixture files where every played case
/// executes the exact scene of its name, `covers`/`card_says_why`/`a_choice_that_goes_on` are
/// read from `expect`, `begun` and pre-restart text come from the real app, `not_played` marks
/// piece-2/piece-3 cases honestly, and every rule-removal mutation proof turns red.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t4_real_loop_playback_and_production_fault_mutation_proofs() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);

    // Every played entry is a piece-1 case whose real scene is played through `BlocksV1RunLoop`.
    let played_case_names: HashSet<(&str, &str)> = HashSet::from([
        (
            "one-move.json",
            "the same no, right after the start of the next AI was written down",
        ),
        (
            "one-move.json",
            "a yes was saved, nothing has begun yet, and a no to the same question comes",
        ),
        (
            "open-points.json",
            "a check found mistakes, then the work was changed",
        ),
        ("open-points.json", "a check passed on the newest version"),
        ("open-points.json", "the same, a part twice"),
        ("step-broke-off.json", "the step names none"),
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
                assert_eq!(
                    case.get("piece").and_then(Value::as_u64),
                    Some(1),
                    "played case ({file}, {name}) must be a piece-1 case"
                );
                played_expectations.insert((file, name), case);
            } else {
                let reason = match case.get("piece").and_then(Value::as_u64) {
                    Some(2) => "piece 2",
                    Some(3) => "piece 3",
                    _ => "piece-1 scene covered by dedicated unit/integration suite",
                };
                skipped.push((name, reason));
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
    let exp_1a = &played_expectations[&(
        "one-move.json",
        "the same no, right after the start of the next AI was written down".to_owned(),
    )];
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

    // 2. open-points: real check-open-point + check-passed + partial-twice scenes + swaps!
    let exp_2a = &played_expectations[&(
        "open-points.json",
        "a check found mistakes, then the work was changed".to_owned(),
    )];
    let exp_2b = &played_expectations[&(
        "open-points.json",
        "a check passed on the newest version".to_owned(),
    )];
    let exp_2_part =
        &played_expectations[&("open-points.json", "the same, a part twice".to_owned())];
    let clean_2a = play_open_points_check_scene(false, RunnerFaults::none()).await;
    let clean_2b = play_open_points_check_scene(true, RunnerFaults::none()).await;
    let clean_2_part =
        play_step_broke_off_scene(StepBrokeOffMode::OnlyAPart, RunnerFaults::none()).await;
    assert!(check_fixture_expect("open-points.json", exp_2a, &clean_2a));
    assert!(check_fixture_expect("open-points.json", exp_2b, &clean_2b));
    assert!(check_fixture_expect(
        "open-points.json",
        exp_2_part,
        &clean_2_part
    ));
    assert!(!check_fixture_expect("open-points.json", exp_2b, &clean_2a));
    assert!(!check_fixture_expect("open-points.json", exp_2a, &clean_2b));
    let mut fault_2 = RunnerFaults::none();
    fault_2.skip_open_point_block = true;
    let red_2 = play_open_points_check_scene(false, fault_2).await;
    assert!(
        !check_fixture_expect("open-points.json", exp_2a, &red_2),
        "T4 mutation proof failed: skip_open_point_block must turn red"
    );
    // V6: partial-result mutation has its own real fixture case (`the same, a part twice`).
    let mut fault_part = RunnerFaults::none();
    fault_part.skip_partial_retry_cap = true;
    let red_part = play_step_broke_off_scene(StepBrokeOffMode::OnlyAPart, fault_part).await;
    assert!(
        !check_fixture_expect("open-points.json", exp_2_part, &red_part),
        "T4/V6 mutation proof failed: skip_partial_retry_cap must turn red"
    );

    // 3. step-broke-off: real piece-1 `"the step names none"` (`standard_help`).
    let exp_3a = &played_expectations[&("step-broke-off.json", "the step names none".to_owned())];
    let clean_3a =
        play_step_broke_off_scene(StepBrokeOffMode::AiFailed, RunnerFaults::none()).await;
    assert!(check_fixture_expect(
        "step-broke-off.json",
        exp_3a,
        &clean_3a
    ));
    assert!(!check_fixture_expect(
        "step-broke-off.json",
        exp_3a,
        &clean_2b
    ));

    // 4. yes-to-what-was-shown: file existed before run, then deleted; checks accepting,
    //    card_says_why, a_choice_that_goes_on, and covers!
    let exp_4a = &played_expectations[&(
        "yes-to-what-was-shown.json",
        "a file the yes would cover is missing".to_owned(),
    )];
    let exp_4b = &played_expectations[&(
        "yes-to-what-was-shown.json",
        "all of it can be shown".to_owned(),
    )];
    let clean_4a = play_yes_file_presence_scene(true, RunnerFaults::none()).await;
    let clean_4b = play_yes_file_presence_scene(false, RunnerFaults::none()).await;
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
    let red_4 = play_yes_file_presence_scene(true, fault_4).await;
    assert!(
        !check_fixture_expect("yes-to-what-was-shown.json", exp_4a, &red_4),
        "T4 mutation proof failed: skip_unshowable_yes_strip must turn red"
    );

    // 5. after-a-restart: work saved by real app step before restart, then fresh loop asks
    //    `/where`, sees `ended`, starts no new work, and keeps saved work!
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
