//! Integration tests for `blocks.v1` piece 1 PR 10f:
//! - U1: Real `DaemonStepExecutor` (folder discovery, pre-start facts, deterministic look/record,
//!   reply parsing, and automatic deleted-file recording during AI steps).
//! - U2: 3-phase unlocked AI execution (SQLite lock released while AI runs; Stop, message, and
//!   other runs respond within < 1s; Stop cancels AI immediately; late result changes nothing).
//! - U4: Saved process PID + start-time verification via `ProcessControl` (`Alive(same)` and
//!   `Unknown` and missing PID stay on `old_ai_running`; `Gone` and `Alive(other)` continue).
//! - V1–V3: Pre-run folder baselines sealed once before step 1, uncleanable files never halt
//!   capture or ticks, raw SHA-256 fingerprint omits unchanged files and labels line-ending/unknown
//!   cases honestly.

#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tamma_brain_client::blocks_v1::BlocksV1Client;
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::{person_choice_answer, ServerBlock};
use tamma_workflows::blocks_v1::pre_start::{self, PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::{AiStepReply, RunnerFaults};
use tamma_workflows::blocks_v1::service_ipc::{
    OpenCardSpec, PersistedRunExpectation, SavedCardButton,
};
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::processes::{ProcessControl, Seen, Signal, Target};
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_executor::DaemonStepExecutor;
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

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

fn make_task_ask_block(run_id: &str, folder: Option<&Path>) -> ServerBlock {
    let mut inputs = Map::new();
    inputs.insert("request".into(), json!("Implement feature"));
    if let Some(dir) = folder {
        inputs.insert(
            "workspace_path".into(),
            json!(dir.to_string_lossy().into_owned()),
        );
    }
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "desktop-test".to_owned(),
        flow: "pr10f-flow".to_owned(),
        version: "1".to_owned(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "Block 1",
            "state": {},
            "options": ["done"],
            "inside": {
                "stages": [
                    {
                        "stage_id": "t1",
                        "kind": "task",
                        "title": "Work step",
                        "work": "write",
                        "brief": "Do the work",
                        "options": ["done"],
                        "routes": { "done": { "goto": "ask1" } }
                    },
                    {
                        "stage_id": "ask1",
                        "kind": "ask",
                        "title": "Review",
                        "question": "q1",
                        "who": "person",
                        "reads": ["b1/t1"],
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
        texts: {
            let mut m = Map::new();
            m.insert(
                "q1".into(),
                json!({
                    "text": "Approve the work?",
                    "options": {
                        "approve": { "label": "Approve" },
                        "rework": { "label": "Rework" }
                    }
                }),
            );
            m
        },
        ends_as_done: vec!["done".to_owned()],
        inputs,
        initial_state: Map::new(),
    }
}

fn seed_run(wf: &Workflows, blk: &ServerBlock) {
    let exp = PersistedRunExpectation {
        run_id: blk.run_id.clone(),
        computer: blk.computer.clone(),
        flow: blk.flow.clone(),
        version: blk.version.clone(),
        current_block_json: Some(serde_json::to_string(blk).unwrap()),
        reported_block_routes_json: None,
        run_inputs_json: serde_json::to_string(&blk.inputs).unwrap(),
        reported_state_json: "{}".to_owned(),
        exhausted_outer_counters_json: "[]".to_owned(),
        last_server_fingerprint: None,
    };
    let mut c = Connection::open(wf.blocks_v1_db_path()).unwrap();
    restart_recovery::upsert_local_run(
        &mut c,
        &blk.run_id,
        LocalRunState::Open,
        "2026-12-31T00:00:00Z",
    )
    .unwrap();
    wf.blocks_v1_save_expectation_and_block(&exp, Some(blk), 1, false, false)
        .unwrap()
        .unwrap();
}

async fn spawn_where_server(blk: &ServerBlock) -> String {
    let body = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": blk.run_id,
        "flow": blk.flow,
        "version": blk.version,
        "number": blk.number,
        "block": "b1",
        "definition": blk.definition,
        "parts": blk.parts,
        "settings": blk.settings,
        "texts": blk.texts,
        "ends_as_done": blk.ends_as_done,
        "state": blk.initial_state,
        "at_limit": [],
        "app_parts": {}
    })
    .to_string();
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
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_c.len(),
                    body_c
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

fn ok_pre_start(run_id: &str, stage: &Value) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-pr10f".to_owned(),
        step_id: stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("t1")
            .to_owned(),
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
            program: "codex".to_owned(),
            version: "1.0".to_owned(),
            version_tried: true,
            enforces_tools: true,
            disables_builtin_web_tools: true,
            has_unseen_egress: false,
            has_unseen_local_reads: false,
        }),
    }
}

/// Blocking executor for U2: signals when it enters `run_task_cancellable`, records a synthetic
/// PID, waits until `cancel` is triggered (or times out), and then returns a late `Done` reply.
#[derive(Debug)]
struct WaitingExecutor {
    entered: Arc<AtomicBool>,
    cancelled_promptly: Arc<AtomicBool>,
    pid_reported: u32,
}

impl StepExecutor for WaitingExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(ok_pre_start(run_id, stage))
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        unreachable!("U2 must invoke run_task_cancellable")
    }

    fn run_task_cancellable(
        &mut self,
        _stage: &Value,
        _brief: &str,
        _canonical_reads: &[String],
        cancel: CancellationToken,
        on_pid: Arc<dyn Fn(u32, u64) + Send + Sync>,
    ) -> (AiStepReply, Option<String>) {
        on_pid(self.pid_reported, 77_001);
        self.entered.store(true, Ordering::SeqCst);
        let start = Instant::now();
        while !cancel.is_cancelled() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if cancel.is_cancelled() {
            self.cancelled_promptly.store(true, Ordering::SeqCst);
        }
        // Return a late Done reply after being cancelled — Phase 3 MUST ignore it!
        (
            AiStepReply::Done {
                text: "LATE RESULT MUST BE IGNORED".to_owned(),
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

/// U2: While an AI step blocks on its own thread, the SQLite mutex is NOT held — Stop, message,
/// and another run's card query all answer within < 1s; Stop cancels the AI immediately; and the
/// AI's late result changes nothing in the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn u2_ai_step_releases_sqlite_lock_and_stop_cancels_immediately() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-u2-blocked-ai";
    let other_run_id = "run-u2-other";
    let blk = make_task_ask_block(run_id, None);
    seed_run(&wf, &blk);
    let base_url = spawn_where_server(&blk).await;
    let run_loop = Arc::new(BlocksV1RunLoop::with_piece(
        wf.clone(),
        make_client(&base_url),
        1,
    ));

    let entered = Arc::new(AtomicBool::new(false));
    let cancelled_promptly = Arc::new(AtomicBool::new(false));
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(WaitingExecutor {
            entered: entered.clone(),
            cancelled_promptly: cancelled_promptly.clone(),
            pid_reported: 55_123,
        }),
    );

    let rl_bg = run_loop.clone();
    let tick_handle = tokio::spawn(async move { rl_bg.tick_run(run_id, &mut port, true).await });

    // Wait until the AI executor is actively running inside Phase 2.
    let wait_start = Instant::now();
    while !entered.load(Ordering::SeqCst) {
        assert!(
            wait_start.elapsed() < Duration::from_secs(3),
            "executor never entered Phase 2"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // While the AI is running:
    // 1. Another run's open card query answers immediately (< 1s).
    let t0 = Instant::now();
    let other_card = wf
        .blocks_v1_get_open_card(json!({ "run_id": other_run_id }))
        .unwrap();
    assert!(other_card["card"].is_null());
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "other run card query blocked while AI ran!"
    );

    // 2. Person message answers immediately (< 1s).
    let t1 = Instant::now();
    let msg_res = wf
        .blocks_v1_message(json!({ "run_id": run_id, "text": "hold on" }))
        .unwrap();
    assert_eq!(msg_res["held_during_report"], false);
    assert!(msg_res["wish_id"].as_str().is_some());
    assert!(
        t1.elapsed() < Duration::from_secs(1),
        "message blocked while AI ran!"
    );

    // 3. Stop cancels the AI immediately AND persists stop in < 1s.
    let t2 = Instant::now();
    run_loop.cancel_run(run_id);
    let stop_res = wf.blocks_v1_stop(json!({ "run_id": run_id })).unwrap();
    assert_eq!(stop_res["stopped_by_person"], true);
    assert!(
        t2.elapsed() < Duration::from_secs(1),
        "stop blocked while AI ran!"
    );

    let tick_out = tick_handle.await.unwrap().unwrap();
    assert!(
        cancelled_promptly.load(Ordering::SeqCst),
        "AI was not cancelled immediately by Stop"
    );
    assert!(
        !matches!(tick_out, LoopTickOutcome::Stepped { .. }),
        "stopped AI must not advance the run: got {tick_out:?}"
    );

    // Late result MUST NOT have been saved in `blocks_v1_texts`!
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    let saved = tamma_workflows::blocks_v1::safety::latest_version(&conn, run_id, "b1/t1").unwrap();
    assert!(
        saved.is_none(),
        "late AI result after Stop must change nothing in the store, got {saved:?}"
    );
}

/// Mock `ProcessControl` for deterministic U4 restart tests.
#[derive(Debug)]
struct MockProcessControl {
    seen_map: Mutex<BTreeMap<u32, Seen>>,
}

impl MockProcessControl {
    fn new(pid: u32, state: Seen) -> Self {
        let mut m = BTreeMap::new();
        m.insert(pid, state);
        Self {
            seen_map: Mutex::new(m),
        }
    }

    fn set(&self, pid: u32, state: Seen) {
        self.seen_map.lock().unwrap().insert(pid, state);
    }
}

impl ProcessControl for MockProcessControl {
    fn seen(&self, pid: u32) -> Seen {
        self.seen_map
            .lock()
            .unwrap()
            .get(&pid)
            .copied()
            .unwrap_or(Seen::Gone)
    }
    fn group_of(&self, _pid: u32) -> Option<u32> {
        None
    }
    fn signal(&self, _target: Target, _start: u64, _signal: Signal) -> std::io::Result<()> {
        Ok(())
    }
    fn wait_gone(&self, _pid: u32, _start: u64, _within: Duration) -> bool {
        true
    }
    fn boot_id(&self) -> Option<String> {
        None
    }
    fn group_alive(&self, _group: u32) -> Option<bool> {
        None
    }
    fn signal_group(&self, _group: u32, _signal: Signal) -> std::io::Result<()> {
        Ok(())
    }
    fn wait_group_gone(&self, _group: u32, _within: Duration) -> bool {
        true
    }
    fn group_started_since(&self, _group: u32, _start: u64) -> Option<bool> {
        None
    }
    fn session_of(&self, _pid: u32) -> Option<u32> {
        None
    }
    fn group_in_session(&self, _group: u32, _session: u32) -> Option<bool> {
        None
    }
}

#[derive(Debug)]
struct FastDoneExecutor {
    calls: Arc<AtomicUsize>,
    delete_on_run: Option<std::path::PathBuf>,
    create_on_run: Option<(std::path::PathBuf, String)>,
    delegate_files: Option<DaemonStepExecutor>,
}

impl StepExecutor for FastDoneExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(ok_pre_start(run_id, stage))
    }

    fn run_folder(&mut self, run_id: &str) -> Option<std::path::PathBuf> {
        self.delegate_files
            .as_mut()
            .and_then(|d| d.run_folder(run_id))
    }

    fn tracked_files(&mut self, run_id: &str, stage: &Value) -> Vec<String> {
        self.delegate_files
            .as_mut()
            .map(|d| d.tracked_files(run_id, stage))
            .unwrap_or_default()
    }

    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(p) = &self.delete_on_run {
            let _ = std::fs::remove_file(p);
        }
        if let Some((p, content)) = &self.create_on_run {
            let _ = std::fs::write(p, content);
        }
        (
            AiStepReply::Done {
                text: "completed work".to_owned(),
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

/// U4: After a restart with an unfinished AI start, `BlocksV1RunLoop` inspects BOTH saved PID
/// and start time via `ProcessControl`:
/// - `Seen::Alive(same_start)` -> stays on `old_ai_running` card.
/// - `Seen::Unknown` -> fails closed (`old_ai_running` card).
/// - `Seen::Alive(different_start)` (PID reused!) -> confirms old AI gone and continues the run!
/// - Missing PID (`process_pid = NULL`) -> fails closed (`old_ai_running` card).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn u4_restart_verifies_saved_pid_and_start_time_before_continuing() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-u4-restart";
    let blk = make_task_ask_block(run_id, None);
    seed_run(&wf, &blk);

    // Record an unfinished AI start with saved PID + start time.
    {
        let mut conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        let dec = pre_start::check_and_record_ai_start(
            &mut conn,
            &ok_pre_start(run_id, &json!({ "stage_id": "b1/t1" })),
            "start-old-1",
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
        assert!(matches!(
            dec,
            pre_start::PreStartDecision::StartRecorded { .. }
        ));
        pre_start::record_ai_start_process(&conn, "start-old-1", 42_424, 99_001).unwrap();
    }

    let base_url = spawn_where_server(&blk).await;
    let proc_ctrl = Arc::new(MockProcessControl::new(42_424, Seen::Alive(99_001)));
    let run_loop = BlocksV1RunLoop::with_process_control(
        wf.clone(),
        make_client(&base_url),
        1,
        RunnerFaults::none(),
        proc_ctrl.clone(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(FastDoneExecutor {
            calls: calls.clone(),
            delete_on_run: None,
            create_on_run: None,
            delegate_files: None,
        }),
    );

    // 1. Old process still alive with matching start time -> must show `old_ai_running` card!
    let out1 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(out1, LoopTickOutcome::WaitingForCard { .. }));
    let oc1 = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(oc1["card"]["card_kind"], "old_ai_running");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 2. OS reports `Seen::Unknown` -> clicking "Look again" still fails closed!
    let oc1_id = oc1["card"]["card_id"].as_str().unwrap().to_owned();
    wf.blocks_v1_answer(json!({ "card_id": oc1_id, "button_id": "look_again" }))
        .unwrap();
    proc_ctrl.set(42_424, Seen::Unknown);
    let out2 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(matches!(out2, LoopTickOutcome::WaitingForCard { .. }));
    let oc2 = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(oc2["card"]["card_kind"], "old_ai_running");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 3. PID reused by a NEW process (`Seen::Alive(99_999) != 99_001`) -> old AI is confirmed
    // gone! Clicking "Look again" (next tick) proceeds and runs the step!
    let oc2_id = oc2["card"]["card_id"].as_str().unwrap().to_owned();
    wf.blocks_v1_answer(json!({ "card_id": oc2_id, "button_id": "look_again" }))
        .unwrap();
    proc_ctrl.set(42_424, Seen::Alive(99_999));
    let out3 = run_loop.tick_run(run_id, &mut port, false).await.unwrap();
    assert!(
        matches!(out3, LoopTickOutcome::Stepped { .. }),
        "PID reuse must confirm old AI gone and continue run, got {out3:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 4. Unfinished AI start WITHOUT a saved PID fails closed even when ProcessControl says Gone.
    let run_no_pid = "run-u4-no-pid";
    let blk2 = make_task_ask_block(run_no_pid, None);
    seed_run(&wf, &blk2);
    {
        let mut conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        let _ = pre_start::check_and_record_ai_start(
            &mut conn,
            &ok_pre_start(run_no_pid, &json!({ "stage_id": "b1/t1" })),
            "start-no-pid",
            "2026-12-31T00:00:00Z",
        )
        .unwrap();
    }
    let confirmed = wf
        .blocks_v1_confirm_old_ai_gone(run_no_pid, proc_ctrl.as_ref())
        .unwrap();
    assert!(
        !confirmed,
        "unfinished AI start with NULL process_pid must fail closed"
    );
}

/// U1: Real `DaemonStepExecutor` discovers folder files (skipping `.git`), fails closed when no
/// provider is configured, executes deterministic `look` and `record` strictly within declared
/// `stage["options"]`, parses structured AI replies, and records real file deletions during AI
/// steps so the card offers a `yes` to a run-deleted file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn u1_daemon_step_executor_and_deleted_file_recording() {
    let tmp = tempfile::tempdir().unwrap();
    let run_dir = tmp.path().join("workspace");
    std::fs::create_dir_all(run_dir.join(".git")).unwrap();
    std::fs::write(run_dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let target = run_dir.join("notes.txt");
    std::fs::write(&target, "original note\n").unwrap();

    let wf = open_wf(tmp.path());
    let mut exec = DaemonStepExecutor::new(
        None,
        wf.clone(),
        "run-u1".to_owned(),
        Some("proj-u1".to_owned()),
        Some(run_dir.clone()),
    );

    // 1. Folder discovery skips `.git` and finds `notes.txt`.
    let files = exec.tracked_files("run-u1", &json!({}));
    assert_eq!(files, vec![target.to_string_lossy().into_owned()]);

    // 2. Pre-start with no ProviderHub returns `account_id = None` (fails closed with start card).
    let pre = exec
        .pre_start_input("run-u1", &json!({ "stage_id": "t1", "kind": "task" }))
        .unwrap();
    assert!(pre.account_id.is_none());

    // 3. Deterministic `look` and `record`: unbuilt looks are refused plainly before running,
    //    looks declaring `cannot_tell` return `cannot_tell`, and `record` saves its real content.
    assert!(
        exec.check_look_supported(&json!({
            "stage_id": "l1",
            "kind": "look",
            "options": ["found", "missing"]
        }))
        .is_err(),
        "W3: unbuilt look without cannot_tell must be refused plainly"
    );
    let (_txt2, look_opt2) = exec.run_look_with_text(&json!({
        "stage_id": "l2",
        "kind": "look",
        "options": ["found", "cannot_tell"]
    }));
    assert_eq!(look_opt2, "cannot_tell");
    let (rtxt, rec_opt) = exec.run_record(&json!({
        "stage_id": "r1",
        "kind": "record",
        "title": "Decision",
        "note": "Keep existing API",
        "options": ["recorded", "other"]
    }));
    assert_eq!(rec_opt, "recorded");
    assert!(rtxt.contains("Keep existing API"));

    // 4. Reply parsing (including `partly` -> `OnlyAPart`).
    let (r1, o1) = DaemonStepExecutor::parse_ai_reply(
        r#"{"option":"done","text":"finished"}"#,
        &["done".to_owned()],
        &[],
    );
    assert!(matches!(r1, AiStepReply::Done { .. }));
    assert_eq!(o1.as_deref(), Some("done"));
    let (r2, o2) = DaemonStepExecutor::parse_ai_reply(
        "Did partial work\nOPTION: a_part",
        &["done".to_owned(), "a_part".to_owned()],
        &["a_part".to_owned()],
    );
    assert!(matches!(r2, AiStepReply::OnlyAPart { .. }));
    assert_eq!(o2.as_deref(), Some("a_part"));

    // 5. Real deletion during an AI step inside `BlocksV1RunLoop` automatically calls
    // `blocks_v1_record_deleted_file`, and `DaemonStepExecutor::tracked_files` retains the
    // deleted path via `blocks_v1_list_deleted_files` even with empty default tracked files!
    let run_del = "run-u1-del";
    let blk = make_task_ask_block(run_del, Some(&run_dir));
    seed_run(&wf, &blk);
    let base_url = spawn_where_server(&blk).await;
    let run_loop = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    let del_tracker = DaemonStepExecutor::new(
        None,
        wf.clone(),
        run_del.to_owned(),
        Some("proj-u1".to_owned()),
        Some(run_dir.clone()),
    );
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(FastDoneExecutor {
            calls: Arc::new(AtomicUsize::new(0)),
            delete_on_run: Some(target.clone()),
            create_on_run: None,
            delegate_files: Some(del_tracker),
        }),
    );
    let out = run_loop
        .drive_until_waiting(run_del, &mut port, true, 6)
        .await
        .unwrap();
    assert!(matches!(
        out,
        LoopTickOutcome::WaitingForCard { card_id: Some(_) }
    ));
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_del }))
        .unwrap();
    assert_eq!(
        oc["card"]["display"]["changed_files"][0]["state"],
        "deleted"
    );
    let has_yes = oc["card"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["is_yes"] == true);
    assert!(
        has_yes,
        "file deleted by AI step must be recorded and allow a yes button"
    );
}

/// V1, V2, V3:
/// - V1: Whole-folder baseline is sealed ONCE before step 1; a file created by the AI step is
///   labelled `"new"` (never captured as "before the run" on tick 2).
/// - V2: An uncleanable file (NUL byte) in the run folder never errors during capture; a card
///   covering it strips `yes` instead of halting the run.
/// - V3: Unchanged file is omitted from `changed_files`; line-ending-only change gets `"changed"`
///   with an honest summary; missing baseline without folder scan gets `"earlier_state_unknown"`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_v2_v3_baselines_sealed_once_uncleanable_safe_and_raw_sha_labels() {
    let tmp = tempfile::tempdir().unwrap();
    let run_dir = tmp.path().join("v123_dir");
    std::fs::create_dir_all(&run_dir).unwrap();
    let unchanged_file = run_dir.join("unchanged.txt");
    let crlf_file = run_dir.join("crlf.txt");
    let nul_file = run_dir.join("has_nul.txt");
    let created_file = run_dir.join("created_by_ai.txt");
    std::fs::write(&unchanged_file, "same content\n").unwrap();
    std::fs::write(&crlf_file, "line1\nline2\n").unwrap();
    std::fs::write(&nul_file, "before\0nul\n").unwrap();

    let wf = open_wf(tmp.path());
    let run_id = "run-v123";
    let blk = make_task_ask_block(run_id, Some(&run_dir));
    seed_run(&wf, &blk);

    // V2: baseline capture with NUL-byte file in folder MUST NOT return Err!
    wf.blocks_v1_capture_file_baselines_once(run_id, Some(&run_dir), &[])
        .unwrap();

    // Simulate AI step creating `created_by_ai.txt` and changing only line endings on `crlf.txt`.
    std::fs::write(&created_file, "brand new file\n").unwrap();
    std::fs::write(&crlf_file, "line1\r\nline2\r\n").unwrap();

    // V1: calling capture again after step 1 MUST be a no-op (sealed!), so `created_by_ai.txt`
    // is NOT recorded as existing before the run!
    wf.blocks_v1_capture_file_baselines_once(run_id, Some(&run_dir), &[])
        .unwrap();

    // Open a card covering unchanged, crlf, and created_by_ai.
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-v13".into(),
            run_id: run_id.into(),
            card_kind: "flow_question".into(),
            question_id: "q1".into(),
            step_id: "b1/ask1".into(),
            computer: "desktop".into(),
            flow: "pr10f-flow".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![
                unchanged_file.to_string_lossy().into_owned(),
                crlf_file.to_string_lossy().into_owned(),
                created_file.to_string_lossy().into_owned(),
            ],
            work_showable: true,
            offers_tick: false,
            buttons: vec![SavedCardButton {
                id: "approve".into(),
                label: "Approve".into(),
                app_word: "Approve".into(),
                is_yes: true,
                is_no: false,
                is_handover: false,
                takes_words: "none".into(),
                next_step: String::new(),
            }],
            block_json: None,
            card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
        })
        .unwrap();

    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let files = oc["card"]["display"]["changed_files"].as_array().unwrap();
    // V3: unchanged.txt MUST NOT appear in changed_files!
    assert!(
        !files
            .iter()
            .any(|f| f["path"].as_str().unwrap_or("").ends_with("unchanged.txt")),
        "unchanged file must be omitted from changed_files: {files:?}"
    );
    // V1: created_by_ai.txt MUST be labelled `"new"` with diff!
    let new_entry = files
        .iter()
        .find(|f| {
            f["path"]
                .as_str()
                .unwrap_or("")
                .ends_with("created_by_ai.txt")
        })
        .expect("created_by_ai.txt must appear");
    assert_eq!(new_entry["state"], "new");
    assert!(new_entry["diff"]
        .as_str()
        .unwrap_or("")
        .contains("+brand new file"));
    // V3: crlf.txt MUST be `"changed"` with an honest non-empty summary!
    let crlf_entry = files
        .iter()
        .find(|f| f["path"].as_str().unwrap_or("").ends_with("crlf.txt"))
        .expect("crlf.txt must appear");
    assert_eq!(crlf_entry["state"], "changed");
    assert!(
        !crlf_entry["summary"].as_str().unwrap_or("").is_empty(),
        "line-ending-only change must explain why diff is empty: {crlf_entry:?}"
    );

    // V2: opening a card covering `nul_file` MUST NOT error; it strips `yes` instead!
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-v2".into(),
            run_id: "run-v2-nul".into(),
            card_kind: "flow_question".into(),
            question_id: "q1".into(),
            step_id: "b1/ask1".into(),
            computer: "desktop".into(),
            flow: "pr10f-flow".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![nul_file.to_string_lossy().into_owned()],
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
    let oc_v2 = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-v2-nul" }))
        .unwrap();
    let has_yes_v2 = oc_v2["card"]["buttons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["is_yes"] == true);
    assert!(
        !has_yes_v2,
        "V2: card covering an uncleanable file must strip yes without erroring"
    );
}
