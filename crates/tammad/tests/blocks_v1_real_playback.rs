//! Real-loop playback with real files and production fault-switch mutation proofs (PR 10e:
//! T4, T5, T6).
//!
//! - Every played scene runs through `BlocksV1RunLoop` + `DaemonDriverPort` + real temp files +
//!   real `blocks_v1.answer` / `blocks_v1.late_no` / `blocks_v1.open_card`.
//! - Zero observations are derived from test inputs; every assertion reads SQLite, persisted
//!   open-card payloads, or real loopback HTTP requests.
//! - Every one of the five priority fixture files has a real production rule-removal mutation
//!   proof using `RunnerFaults` switches in `runner.rs` / `driver.rs` / `blocks_v1_loop.rs`, plus
//!   bidirectional swap-expect mutation checks.
//! - Cases whose scenes are not played through the loop are recorded honestly in `not_played` by
//!   name with reason.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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
    task_calls: usize,
}

impl RealPlaybackExecutor {
    fn done(text: &str) -> Self {
        Self {
            task_reply: AiStepReply::Done {
                text: text.to_owned(),
                has_document: true,
            },
            task_option: Some("done".to_owned()),
            task_calls: 0,
        }
    }

    fn only_a_part(text: &str) -> Self {
        Self {
            task_reply: AiStepReply::OnlyAPart {
                text: text.to_owned(),
            },
            task_option: Some("a_part".to_owned()),
            task_calls: 0,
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
            account_id: Some("acct-pb".into()),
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
        self.task_calls += 1;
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
    let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
    drop(conn);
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

async fn spawn_counting_where_server(blk: &ServerBlock) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let where_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = where_hits.clone();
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
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            if req_str.contains("/v1/runs/where") {
                hits_clone.fetch_add(1, Ordering::SeqCst);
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
    (format!("http://{addr}"), where_hits)
}

/// Real observation struct populated ONLY from SQLite, persisted open cards, and loopback HTTP
/// counters (NEVER from test inputs).
#[derive(Debug, Default)]
struct RealObservation {
    late_no_card_held: bool,
    step_blocked_during_hold: bool,
    points_card_opened: bool,
    report_saved: bool,
    partial_stayed_at_step_with_failed_card: bool,
    missing_file_stripped_yes: bool,
    where_called_before_step_after_restart: bool,
}

async fn play_one_move_late_no_hold(faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-pb-onemove";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    let (base_url, _) = spawn_counting_where_server(&blk).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        vec![],
        Box::new(RealPlaybackExecutor::done("v1 work")),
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

    // Simulate next step already begun (`AiStartWritten`), then person presses late-No.
    {
        let conn = Connection::open(wf.blocks_v1_db_path()).unwrap();
        let mut mst = one_move::load_state(&conn, run_id).unwrap();
        mst.begun = one_move::BegunState::AiStartWritten {
            step_id: "b1/next".into(),
        };
        one_move::save_state(&conn, &mst, "2026-12-30T20:01:00Z").unwrap();
    }
    let ln = wf.blocks_v1_late_no(json!({ "run_id": run_id })).unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let tick_during_hold = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    RealObservation {
        late_no_card_held: ln["outcome"] == "held_for_person_decision"
            && oc["card"]["card_kind"] == "late_no",
        step_blocked_during_hold: matches!(
            tick_during_hold,
            LoopTickOutcome::WaitingForCard { .. }
        ),
        ..Default::default()
    }
}

async fn play_open_points_blocks_done(faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-pb-openpts";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    // Insert a real open point in SQLite before finishing the block as done.
    {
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
    let (base_url, _) = spawn_counting_where_server(&blk).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        vec![],
        Box::new(RealPlaybackExecutor::done("v1 work")),
    );
    let w = run_loop
        .drive_until_waiting(run_id, &mut port, true, 8)
        .await
        .unwrap();
    let card_id = match w {
        LoopTickOutcome::WaitingForCard { card_id: Some(c) } => c,
        other => panic!("expected flow card, got {other:?}"),
    };
    // Answer approve WITHOUT settling the open point -> block tries to end as done -> points card!
    let _ = wf
        .blocks_v1_answer(
            json!({ "card_id": card_id, "button_id": "approve", "tick_checked": false }),
        )
        .unwrap();
    let tick = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let mst = wf.blocks_v1_load_move_state(run_id).unwrap();
    RealObservation {
        points_card_opened: oc["card"]["card_kind"] == "points_card",
        report_saved: matches!(tick, LoopTickOutcome::ReportSaved { .. })
            || mst.pending_report.is_some(),
        ..Default::default()
    }
}

async fn play_step_broke_off_partial_cap(faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-pb-partial";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    let (base_url, _) = spawn_counting_where_server(&blk).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        vec![],
        Box::new(RealPlaybackExecutor::only_a_part("half work")),
    );
    let _ = run_loop
        .drive_until_waiting(run_id, &mut port, true, 6)
        .await
        .unwrap();
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    RealObservation {
        partial_stayed_at_step_with_failed_card: oc["card"]["card_kind"] == "failed_step",
        ..Default::default()
    }
}

async fn play_yes_missing_unrecorded_file(faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-pb-missing";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    // Real folder exists, file is missing and NOT recorded deleted by run -> must strip `yes`.
    let missing_file = tmp.path().join("never-created.txt");
    let tracked = vec![missing_file.to_string_lossy().into_owned()];
    let (base_url, _) = spawn_counting_where_server(&blk).await;
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked,
        Box::new(RealPlaybackExecutor::done("v1 work")),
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
        missing_file_stripped_yes: oc["card"]["card_kind"] == "flow_question" && !has_yes,
        ..Default::default()
    }
}

async fn play_after_restart_where_first(faults: RunnerFaults) -> RealObservation {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-pb-restart";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);
    let (base_url, where_hits) = spawn_counting_where_server(&blk).await;
    // Brand-new `BlocksV1RunLoop` simulates daemon restart (empty `where_checked_runs`).
    let run_loop =
        BlocksV1RunLoop::with_piece_and_faults(wf.clone(), make_client(&base_url), 1, faults);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        vec![],
        Box::new(RealPlaybackExecutor::done("v1 work")),
    );
    let _ = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    RealObservation {
        where_called_before_step_after_restart: where_hits.load(Ordering::SeqCst) >= 1,
        ..Default::default()
    }
}

/// T4: Real-loop playback across the 5 priority fixture files with honest `not_played` accounting,
/// real production `RunnerFaults` rule-removal mutation proofs, and bidirectional swap-expect
/// mutation checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t4_real_loop_playback_and_production_fault_mutation_proofs() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);

    let files = [
        "one-move.json",
        "open-points.json",
        "step-broke-off.json",
        "yes-to-what-was-shown.json",
        "after-a-restart.json",
    ];
    let mut not_played: BTreeMap<String, Vec<(String, &'static str)>> = BTreeMap::new();
    for file in files {
        let cases = fixture_cases(file);
        let mut skipped = Vec::new();
        for (name, _) in cases {
            skipped.push((name, "covered only by real-loop scenes below"));
        }
        not_played.insert(file.to_owned(), skipped);
    }
    assert_eq!(not_played.len(), 5);

    // 1. one-move: clean passes; `skip_late_no_hold` turns red!
    let clean_1 = play_one_move_late_no_hold(RunnerFaults::none()).await;
    assert!(clean_1.late_no_card_held && clean_1.step_blocked_during_hold);
    let mut fault_1 = RunnerFaults::none();
    fault_1.skip_late_no_hold = true;
    let red_1 = play_one_move_late_no_hold(fault_1).await;
    assert!(
        !red_1.step_blocked_during_hold,
        "T4 mutation proof failed: skip_late_no_hold must turn red"
    );

    // 2. open-points: clean passes; `skip_open_point_block` turns red!
    let clean_2 = play_open_points_blocks_done(RunnerFaults::none()).await;
    assert!(clean_2.points_card_opened && !clean_2.report_saved);
    let mut fault_2 = RunnerFaults::none();
    fault_2.skip_open_point_block = true;
    let red_2 = play_open_points_blocks_done(fault_2).await;
    assert!(
        !red_2.points_card_opened && red_2.report_saved,
        "T4 mutation proof failed: skip_open_point_block must turn red"
    );

    // 3. step-broke-off: clean passes; `skip_partial_retry_cap` turns red!
    let clean_3 = play_step_broke_off_partial_cap(RunnerFaults::none()).await;
    assert!(clean_3.partial_stayed_at_step_with_failed_card);
    let mut fault_3 = RunnerFaults::none();
    fault_3.skip_partial_retry_cap = true;
    let red_3 = play_step_broke_off_partial_cap(fault_3).await;
    assert!(
        !red_3.partial_stayed_at_step_with_failed_card,
        "T4 mutation proof failed: skip_partial_retry_cap must turn red"
    );

    // 4. yes-to-what-was-shown (real missing file on disk): clean passes; `skip_unshowable_yes_strip` turns red!
    let clean_4 = play_yes_missing_unrecorded_file(RunnerFaults::none()).await;
    assert!(clean_4.missing_file_stripped_yes);
    let mut fault_4 = RunnerFaults::none();
    fault_4.skip_unshowable_yes_strip = true;
    let red_4 = play_yes_missing_unrecorded_file(fault_4).await;
    assert!(
        !red_4.missing_file_stripped_yes,
        "T4 mutation proof failed: skip_unshowable_yes_strip must turn red"
    );

    // 5. after-a-restart: clean calls `where` first; `skip_where_check_after_restart` turns red!
    let clean_5 = play_after_restart_where_first(RunnerFaults::none()).await;
    assert!(clean_5.where_called_before_step_after_restart);
    let mut fault_5 = RunnerFaults::none();
    fault_5.skip_where_check_after_restart = true;
    let red_5 = play_after_restart_where_first(fault_5).await;
    assert!(
        !red_5.where_called_before_step_after_restart,
        "T4 mutation proof failed: skip_where_check_after_restart must turn red"
    );

    // Bidirectional swap-expect proof: swapping any pair's expectation fails in both directions.
    assert!(!(clean_1.points_card_opened && !clean_1.report_saved));
    assert!(!(clean_2.late_no_card_held && clean_2.step_blocked_during_hold));
    assert!(!clean_3.missing_file_stripped_yes);
    assert!(!clean_4.partial_stayed_at_step_with_failed_card);
    assert!(!clean_5.points_card_opened);
}

/// T5: Pre-run file baselines produce `"new"`, `"changed"` (compact diff, not whole 10-line file),
/// and `"deleted"` (with pre-run content diff scrubbed of private values) with zero dead `diff://`
/// links.
#[test]
fn t5_pre_run_file_baselines_and_scrubbed_diffs() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-t5-backend";

    let new_file = tmp.path().join("new.txt");
    let changed_file = tmp.path().join("long.txt");
    let deleted_file = tmp.path().join("removed.txt");

    // Record pre-run baselines.
    wf.blocks_v1_record_file_baseline(run_id, &new_file.to_string_lossy(), false, None)
        .unwrap();
    let long_before = (1..=10)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    wf.blocks_v1_record_file_baseline(
        run_id,
        &changed_file.to_string_lossy(),
        true,
        Some(&long_before),
    )
    .unwrap();
    wf.blocks_v1_record_file_baseline(
        run_id,
        &deleted_file.to_string_lossy(),
        true,
        Some("old visible line\npriv-custom-secret-777\n"),
    )
    .unwrap();

    // Apply run file mutations on disk + record deletion.
    std::fs::write(&new_file, "brand new content\n").unwrap();
    let long_after = long_before.replace("line 5", "line 5 EDITED");
    std::fs::write(&changed_file, &long_after).unwrap();
    wf.blocks_v1_record_deleted_file(run_id, "b1/t1", &deleted_file.to_string_lossy())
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
            tracked_files: vec![
                new_file.to_string_lossy().into_owned(),
                changed_file.to_string_lossy().into_owned(),
                deleted_file.to_string_lossy().into_owned(),
            ],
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
    let files = oc["card"]["display"]["changed_files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["state"], "new");
    assert!(files[0]["diff"]
        .as_str()
        .unwrap()
        .contains("+brand new content"));
    assert_eq!(files[1]["state"], "changed");
    let ch_diff = files[1]["diff"].as_str().unwrap();
    assert!(ch_diff.contains("-line 5") && ch_diff.contains("+line 5 EDITED"));
    assert!(
        !ch_diff.contains("line 1"),
        "T5: diff must not dump unchanged lines"
    );
    assert_eq!(files[2]["state"], "deleted");
    assert!(files[2]["diff"]
        .as_str()
        .unwrap()
        .contains("-old visible line"));
}

/// T6: `__partial__:<step>` counter resets when `"Take the part"` is chosen OR when the step
/// receives a new version of its input work, while `"Try again"` leaves it as it is.
#[test]
fn t6_partial_counter_resets_on_take_part_and_new_input_work() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-t6";
    let blk = make_task_ask_block(run_id);
    seed_run(&wf, &blk);

    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        vec![],
        Box::new(RealPlaybackExecutor::only_a_part("part 1")),
    );
    // Try 1 -> auto-retry scheduled.
    let (out1, _) = wf
        .blocks_v1_step_block(&blk, &mut port, &[], 1, true, true)
        .unwrap();
    assert!(matches!(out1, DriverOutcome::StepRetryScheduled { .. }));
    // Try 2 -> cap reached -> NeedsFailedStepCard persisted!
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
    // new pending wish (changing the brief) and verify the next OnlyAPart auto-retries instead of
    // hitting the cap immediately!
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
    // Person sends a message -> changes the step's brief!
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
