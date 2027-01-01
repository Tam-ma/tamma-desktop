//! End-to-end daemon run-loop, `DaemonDriverPort`, app-card writers, and safety tests for
//! `blocks.v1` piece 1 (PR 10d: R1, R2, R9, R10, R11b, R12, T1, T2, T3).
//!
//! `SUPPORTED_BLOCKS_V1_PIECE` remains `0` throughout this PR; tests explicitly configure
//! `BlocksV1RunLoop::with_piece(..., 1)` while asserting the production switch is still `0`.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use tamma_brain_client::blocks_v1::{BlocksV1Client, RunsStartRequest};
use tamma_brain_client::HttpSettings;
use tamma_workflows::blocks_v1::approvals::{Answerer, CardAnswer, ShownCard};
use tamma_workflows::blocks_v1::driver::{BlockDriver, DriverOutcome, DriverPort, ServerBlock};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start::{
    PreStartDecision, PreStartInput, ProgramVerification, StartCard, StartCardButton,
};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState, RestartDecision};
use tamma_workflows::blocks_v1::runner::AiStepReply;
use tamma_workflows::blocks_v1::service_ipc::{
    self, OpenCardSpec, PersistedRunExpectation, SavedCardButton,
};
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_loop::{BlocksV1RunLoop, DaemonDriverPort, LoopTickOutcome, StepExecutor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_reference_http_server(flow_rel: &str) -> (ChildGuard, String) {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let wrapper =
        manifest_dir.join("../tamma-workflows/tests/fixtures/blocks_v1_r18/http_wrapper.py");
    let python_candidates = if cfg!(windows) {
        vec!["python", "python3"]
    } else {
        vec!["python3", "python"]
    };
    let mut last_err = String::new();
    for py in python_candidates {
        match Command::new(py)
            .arg("-I")
            .arg(&wrapper)
            .arg(flow_rel)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(mut child) => {
                let Some(stdout) = child.stdout.take() else {
                    let _ = child.kill();
                    let _ = child.wait();
                    last_err = format!("{py}: stdout was not piped");
                    continue;
                };
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                if let Err(e) = reader.read_line(&mut line) {
                    let _ = child.kill();
                    let _ = child.wait();
                    last_err = format!("{py}: read_line failed: {e}");
                    continue;
                }
                let trimmed = line.trim();
                if let Some(url) = trimmed.strip_prefix("READY ") {
                    return (ChildGuard(child), url.to_owned());
                }
                let _ = child.kill();
                let _ = child.wait();
                last_err = format!("{py}: unexpected startup line `{trimmed}`");
            }
            Err(e) => last_err = format!("{py}: {e}"),
        }
    }
    panic!("could not launch Python for http_wrapper.py: {last_err}");
}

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

#[derive(Debug, Default)]
struct FakeLoopExecutor {
    make_list_calls: usize,
    level_choice: Option<String>,
}

impl StepExecutor for FakeLoopExecutor {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-loop".into(),
            step_id: stage["stage_id"].as_str().unwrap_or("s").to_owned(),
            work_kind: stage["work"].as_str().unwrap_or("write").to_owned(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-loop".into()),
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

    fn run_task(&mut self, stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        match stage["stage_id"].as_str().unwrap_or("") {
            "make_list" => {
                self.make_list_calls += 1;
                (
                    AiStepReply::Done {
                        text: format!("LOOP_PLAN_V{}", self.make_list_calls),
                        has_document: true,
                    },
                    Some("done".into()),
                )
            }
            "write" => (
                AiStepReply::Done {
                    text: "LOOP_FINAL_TEXT".into(),
                    has_document: true,
                },
                Some("done".into()),
            ),
            "check" => (
                AiStepReply::Done {
                    text: "LOOP_CHECK_GOOD".into(),
                    has_document: true,
                },
                Some("good".into()),
            ),
            _ => (
                AiStepReply::Done {
                    text: "GENERIC_STEP_OUT".into(),
                    has_document: true,
                },
                Some("done".into()),
            ),
        }
    }

    fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
        let choice = self
            .level_choice
            .clone()
            .unwrap_or_else(|| "approve".to_owned());
        CardAnswer {
            question_id: card.question_id.clone(),
            choice,
            is_yes: true,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Level,
            opens_new_point: false,
        }
    }

    fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
        (Some("look ok".into()), "ok".into())
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("LOOP recorded note".into(), "saved".into())
    }
}

/// R1 + R9: full multi-block run through `BlocksV1RunLoop` + `DaemonDriverPort` against the
/// vendored r18 `server.py` loopback HTTP wrapper, including a simulated daemon restart (`where`
/// first) and real `blocks_v1.answer` + `blocks_v1.open_card` (`last_answer.effect`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r1_full_multi_block_run_loop_with_restart_against_reference_server() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let (_guard, base_url) = spawn_reference_http_server("valid/two-steps-of-one-name.json");
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id_owned = uuid::Uuid::new_v4().to_string();
    let run_id = run_id_owned.as_str();
    let computer_id = uuid::Uuid::new_v4().to_string();
    let work_file = tmp.path().join("draft.md");
    std::fs::write(&work_file, "initial draft content").unwrap();
    let tracked = vec![work_file.to_string_lossy().into_owned()];

    // Session 1: start run (persists start_id BEFORE HTTP), step block 1 to ask_first, answer via
    // real `blocks_v1.answer`, and advance to block 2.
    let loop1 = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    let start_req = RunsStartRequest {
        run_id: run_id.into(),
        computer: computer_id,
        flow: "two-lists".into(),
        inputs: json!({}),
    };
    let start_out = loop1.start_run(&start_req, "work-r1").await.unwrap();
    assert_eq!(start_out, LoopTickOutcome::BlockReady { block_number: 1 });
    assert!(wf.blocks_v1_was_start_ever_sent(run_id).unwrap());

    // Durable expectation was saved alongside block 1.
    let exp1 = wf.blocks_v1_load_expectation(run_id).unwrap().unwrap();
    assert!(exp1.current_block_json.is_some());
    assert!(exp1.last_server_fingerprint.is_some());

    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        tracked.clone(),
        Box::new(FakeLoopExecutor::default()),
    );
    let wait1 = loop1
        .drive_until_waiting(run_id, &mut port, true, 16)
        .await
        .unwrap();
    let card1_id = match wait1 {
        LoopTickOutcome::WaitingForCard { card_id: Some(cid) } => cid,
        other => panic!("expected WaitingForCard on block 1, got {other:?}"),
    };
    // Answer via real `blocks_v1.answer`.
    let ans1 = wf
        .blocks_v1_answer(json!({
            "card_id": card1_id,
            "button_id": "show",
            "tick_checked": false,
        }))
        .unwrap();
    assert_eq!(ans1["status"], "accepted");

    // R9: `blocks_v1.open_card` now returns `last_answer` derived by the daemon.
    let oc_after_1 = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(oc_after_1["last_answer"]["has_last_answer"], true);
    assert!(oc_after_1["last_answer"]["effect"].is_string());

    // Drive until block 1 finishes, sends its report, and receives block 2, then stops on block 2
    // or ask_accept.
    let wait2 = loop1
        .drive_until_waiting(run_id, &mut port, true, 16)
        .await
        .unwrap();
    assert!(
        matches!(wait2, LoopTickOutcome::WaitingForCard { .. }),
        "expected block 2 card wait, got {wait2:?}"
    );

    // Simulate daemon restart: drop `loop1`, construct a fresh `loop2` on the same SQLite DB.
    // `loop2` has an empty `where_checked_runs` set, so its first tick MUST call `where` first.
    drop(loop1);
    let loop2 = BlocksV1RunLoop::with_piece(wf.clone(), make_client(&base_url), 1);
    let oc2 = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    let card2_id = oc2["card"]["card_id"].as_str().unwrap().to_owned();
    let ans2 = wf
        .blocks_v1_answer(json!({
            "card_id": card2_id,
            "button_id": "take",
            "tick_checked": false,
        }))
        .unwrap();
    assert_eq!(ans2["status"], "accepted");

    let final_out = loop2
        .drive_until_waiting(run_id, &mut port, true, 24)
        .await
        .unwrap();
    assert_eq!(
        final_out,
        LoopTickOutcome::RunEnded {
            ended: "completed".into()
        }
    );
}

/// R12: a `/v1/runs/where` answer returning a block number further on than `saved + 1` (e.g.
/// saved=1, server=3) NEVER ends the run; it persists a `where_block_mismatch` card and keeps
/// saved work + saved expectation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r12_where_returning_block_further_on_than_next_shows_mismatch_card() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let run_id = "run-r12-mismatch";

    // Spawn a minimal loopback HTTP server that answers `/v1/runs/where` with block number 3.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body_json = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "demo",
        "version": "1",
        "block": "b3",
        "number": 3,
        "definition": {
            "stage_id": "b3",
            "title": "Block 3",
            "options": ["done"],
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "t1",
                    "kind": "task",
                    "title": "Task",
                    "work": "write",
                    "options": ["done"],
                    "routes": { "done": { "end": "done" } }
                }]
            },
            "routes": { "done": { "end": "completed" } }
        },
        "parts": {},
        "settings": {},
        "texts": {},
        "ends_as_done": ["done"],
        "state": {},
        "app_parts": {},
        "at_limit": []
    })
    .to_string();

    let server_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_json.len(),
                body_json
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    // Seed local block 1 (unfinished) + expectation in SQLite.
    let blk1 = ServerBlock {
        run_id: run_id.into(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        version: "1".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "Block 1",
            "options": ["done"],
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "t1",
                    "kind": "task",
                    "title": "Task",
                    "work": "write",
                    "options": ["done"],
                    "routes": { "done": { "end": "done" } }
                }]
            },
            "routes": { "done": { "goto": "b2" } }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };
    let exp = PersistedRunExpectation {
        run_id: run_id.into(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        version: "1".into(),
        current_block_json: Some(serde_json::to_string(&blk1).unwrap()),
        reported_block_routes_json: Some(json!({ "done": { "goto": "b2" } }).to_string()),
        run_inputs_json: "{}".into(),
        reported_state_json: "{}".into(),
        exhausted_outer_counters_json: "[]".into(),
        last_server_fingerprint: Some("fp-1".into()),
    };
    let init = wf
        .blocks_v1_save_expectation_and_block(&exp, Some(&blk1), 1, false, false)
        .unwrap();
    assert!(init.is_ok());

    // Fresh `BlocksV1RunLoop` ticks -> calls `/v1/runs/where` first -> server returns block 3
    // (further on than 1 + 1) -> MismatchCard!
    let run_loop =
        BlocksV1RunLoop::with_piece(wf.clone(), make_client(&format!("http://{addr}")), 1);
    let mut port = DaemonDriverPort::new(
        wf.blocks_v1_db_path(),
        Vec::new(),
        Box::new(FakeLoopExecutor::default()),
    );
    let out = run_loop.tick_run(run_id, &mut port, true).await.unwrap();
    match out {
        LoopTickOutcome::MismatchCard { card_id, .. } => {
            assert!(
                !card_id.is_empty(),
                "MismatchCard must return the persisted card_id"
            );
        }
        other => panic!("expected MismatchCard for where block 3 vs saved 1, got {other:?}"),
    }
    let oc = wf
        .blocks_v1_get_open_card(json!({ "run_id": run_id }))
        .unwrap();
    assert_eq!(oc["card"]["card_kind"], "where_block_mismatch");
    assert_eq!(
        oc["card"]["display"]["question"],
        "The server is at another place in this run than this computer"
    );
    // Run was NOT ended automatically.
    let move_st = wf.blocks_v1_load_move_state(run_id).unwrap();
    assert!(!matches!(
        move_st.begun,
        one_move::BegunState::RunAlreadyFinished
    ));

    let _ = server_task.await;
}

/// R2 + R9 + R10 + R11b + T1 + T2 + T3 comprehensive verification on the real SQLite store.
#[test]
fn r2_r9_r10_r11b_t1_t2_t3_authoritative_daemon_rules() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = wf.blocks_v1_db_path();
    let now = "2026-12-30T20:00:00Z";

    // --- T1: custom private value in a changed file is scrubbed before persisting card ---
    let secret_file = tmp.path().join("notes.txt");
    std::fs::write(&secret_file, "visible line\npriv-custom-secret-777\nend").unwrap();
    let secret_path_str = secret_file.to_string_lossy().into_owned();
    let cid_t1 = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t1".into(),
            run_id: "run-t1".into(),
            card_kind: "flow_question".into(),
            question_id: "q-t1".into(),
            step_id: "b1/ask".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![secret_path_str.clone()],
            work_showable: true,
            offers_tick: false,
            buttons: vec![SavedCardButton {
                id: "yes_opt".into(),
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
    assert_eq!(cid_t1, "card-t1");
    let oc_t1 = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-t1" }))
        .unwrap();
    let oc_t1_str = oc_t1.to_string();
    assert!(
        !oc_t1_str.contains("priv-custom-secret-777"),
        "T1 violation: private value leaked into open card: {oc_t1_str}"
    );
    assert_eq!(
        oc_t1["card"]["display"]["changed_files"][0]["state"],
        "earlier_state_unknown"
    );

    // --- T2: missing file counts as deleted ONLY when parent folder exists AND run recorded deletion ---
    let sub_dir = tmp.path().join("t2_folder");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let missing_unrecorded = sub_dir.join("vanished.txt");
    let missing_unrecorded_str = missing_unrecorded.to_string_lossy().into_owned();
    // Case A: parent exists, NOT recorded deleted by run -> unshowable, `yes` stripped!
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t2-a".into(),
            run_id: "run-t2".into(),
            card_kind: "flow_question".into(),
            question_id: "q-t2".into(),
            step_id: "b1/ask".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![missing_unrecorded_str.clone()],
            work_showable: true,
            offers_tick: false,
            buttons: vec![
                SavedCardButton {
                    id: "yes_opt".into(),
                    is_yes: true,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "end:done".into(),
                    app_word: "Yes".into(),
                    label: "Yes".into(),
                },
                SavedCardButton {
                    id: "no_opt".into(),
                    is_yes: false,
                    is_no: true,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "s1".into(),
                    app_word: "No".into(),
                    label: "No".into(),
                },
            ],
            block_json: None,
            card_display_json: Some(json!({ "question": "Approve?" }).to_string()),
        })
        .unwrap();
    let oc_t2_a = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-t2" }))
        .unwrap();
    assert_eq!(oc_t2_a["card"]["work_showable"], false);
    assert!(
        oc_t2_a["card"]["buttons"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["is_yes"] == false),
        "T2 Case A: missing unrecorded file must strip `yes`"
    );

    // Case C: record that run deleted the file (parent still exists) -> showable `"deleted"`!
    wf.blocks_v1_record_deleted_file("run-t2", "b1/t1", &missing_unrecorded_str)
        .unwrap();
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t2-c".into(),
            run_id: "run-t2".into(),
            card_kind: "flow_question".into(),
            question_id: "q-t2".into(),
            step_id: "b1/ask".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![missing_unrecorded_str.clone()],
            work_showable: true,
            offers_tick: false,
            buttons: vec![SavedCardButton {
                id: "yes_opt".into(),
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
    let oc_t2_c = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-t2" }))
        .unwrap();
    assert_eq!(oc_t2_c["card"]["work_showable"], true);
    assert_eq!(
        oc_t2_c["card"]["display"]["changed_files"][0]["state"],
        "deleted"
    );
    assert_eq!(oc_t2_c["card"]["buttons"].as_array().unwrap().len(), 1);

    // Case B: parent folder itself is gone -> unshowable even though deletion was recorded!
    std::fs::remove_dir_all(&sub_dir).unwrap();
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t2-b".into(),
            run_id: "run-t2".into(),
            card_kind: "flow_question".into(),
            question_id: "q-t2".into(),
            step_id: "b1/ask".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![missing_unrecorded_str],
            work_showable: true,
            offers_tick: false,
            buttons: vec![SavedCardButton {
                id: "yes_opt".into(),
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
    let oc_t2_b = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-t2" }))
        .unwrap();
    assert_eq!(oc_t2_b["card"]["work_showable"], false);
    assert!(oc_t2_b["card"]["buttons"].as_array().unwrap().is_empty());

    // --- T3: handover cleared ONLY by flow_question, points_card, or failed_step answers ---
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "run-t3", LocalRunState::Open, now).unwrap();
    orchestrator_boundary::record_handover(&mut conn, "run-t3", "open_point", now).unwrap();
    assert!(orchestrator_boundary::is_handed_over(&conn, "run-t3").unwrap());
    // Message does NOT clear handover.
    let _ = wf
        .blocks_v1_message(json!({ "run_id": "run-t3", "text": "hello" }))
        .unwrap();
    assert!(orchestrator_boundary::is_handed_over(&conn, "run-t3").unwrap());
    // Answering `circle_limit` does NOT clear handover.
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t3-circle".into(),
            run_id: "run-t3".into(),
            card_kind: "circle_limit".into(),
            question_id: "circle_limit".into(),
            step_id: "b1/t1".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            buttons: vec![],
            block_json: None,
            card_display_json: Some(json!({}).to_string()),
        })
        .unwrap();
    let _ = wf
        .blocks_v1_answer(json!({
            "card_id": "card-t3-circle",
            "button_id": "go_on",
            "tick_checked": false,
        }))
        .unwrap();
    assert!(
        orchestrator_boundary::is_handed_over(&conn, "run-t3").unwrap(),
        "T3: circle_limit must NOT lift handover"
    );
    // Answering a `flow_question` DOES clear handover in the same tx.
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t3-q".into(),
            run_id: "run-t3".into(),
            card_kind: "flow_question".into(),
            question_id: "q-t3".into(),
            step_id: "b1/ask".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            buttons: vec![SavedCardButton {
                id: "ok".into(),
                is_yes: false,
                is_no: false,
                is_handover: false,
                takes_words: "none".into(),
                next_step: "end:done".into(),
                app_word: "Goes on".into(),
                label: "Goes on".into(),
            }],
            block_json: None,
            card_display_json: Some(json!({}).to_string()),
        })
        .unwrap();
    let ans_t3 = wf
        .blocks_v1_answer(json!({
            "card_id": "card-t3-q",
            "button_id": "ok",
            "tick_checked": false,
        }))
        .unwrap();
    assert_eq!(ans_t3["status"], "accepted");
    assert!(
        !orchestrator_boundary::is_handed_over(&conn, "run-t3").unwrap(),
        "T3: flow_question answer must lift handover"
    );
    // Re-set handover and verify `points_card` clears it too.
    orchestrator_boundary::record_handover(&mut conn, "run-t3", "open_point", now).unwrap();
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t3-pts".into(),
            run_id: "run-t3".into(),
            card_kind: "points_card".into(),
            question_id: "points_card".into(),
            step_id: "b1".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            buttons: vec![],
            block_json: None,
            card_display_json: Some(json!({}).to_string()),
        })
        .unwrap();
    let ans_pts = wf
        .blocks_v1_answer(json!({
            "card_id": "card-t3-pts",
            "button_id": "take_it_as_is",
            "tick_checked": false,
        }))
        .unwrap();
    assert_eq!(ans_pts["status"], "action_applied");
    assert!(
        !orchestrator_boundary::is_handed_over(&conn, "run-t3").unwrap(),
        "T3: points_card answer must lift handover"
    );
    // Re-set handover and verify `failed_step` clears it too.
    orchestrator_boundary::record_handover(&mut conn, "run-t3", "open_point", now).unwrap();
    let _ = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-t3-fail".into(),
            run_id: "run-t3".into(),
            card_kind: "failed_step".into(),
            question_id: "failed:b1/t1".into(),
            step_id: "b1/t1".into(),
            computer: "c1".into(),
            flow: "f".into(),
            version: "1".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            buttons: vec![],
            block_json: None,
            card_display_json: Some(json!({}).to_string()),
        })
        .unwrap();
    let ans_fail = wf
        .blocks_v1_answer(json!({
            "card_id": "card-t3-fail",
            "button_id": "try_again",
            "tick_checked": false,
        }))
        .unwrap();
    assert_eq!(ans_fail["status"], "action_applied");
    assert!(
        !orchestrator_boundary::is_handed_over(&conn, "run-t3").unwrap(),
        "T3: failed_step answer must lift handover"
    );

    // --- R9: `derive_last_answer_state` covers all 4 effects ---
    for (idx, (app_word, takes_words, expected_effect)) in [
        ("No", "none", "default"),
        ("No, end the run", "none", "end_the_run"),
        ("No, work on it again", "none", "work_on_it_again"),
        ("No", "must_be_filled", "ask_me"),
    ]
    .into_iter()
    .enumerate()
    {
        let rid = format!("run-r9-{idx}");
        let cid = format!("card-r9-{idx}");
        restart_recovery::upsert_local_run(&mut conn, &rid, LocalRunState::Open, now).unwrap();
        let _ = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: cid.clone(),
                run_id: rid.clone(),
                card_kind: "flow_question".into(),
                question_id: "q".into(),
                step_id: "b1/ask".into(),
                computer: "c1".into(),
                flow: "f".into(),
                version: "1".into(),
                reads: vec![],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                buttons: vec![
                    SavedCardButton {
                        id: "yes".into(),
                        is_yes: true,
                        is_no: false,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "end:done".into(),
                        app_word: "Yes".into(),
                        label: "Yes".into(),
                    },
                    SavedCardButton {
                        id: "no".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: takes_words.into(),
                        next_step: "s1".into(),
                        app_word: app_word.into(),
                        label: app_word.into(),
                    },
                ],
                block_json: None,
                card_display_json: Some(json!({}).to_string()),
            })
            .unwrap();
        let a = wf
            .blocks_v1_answer(json!({
                "card_id": cid,
                "button_id": "yes",
                "tick_checked": false,
            }))
            .unwrap();
        assert_eq!(a["status"], "accepted");
        let oc = wf
            .blocks_v1_get_open_card(json!({ "run_id": rid }))
            .unwrap();
        assert_eq!(oc["last_answer"]["effect"], expected_effect);
    }

    // --- R10: flow whose option names are ALL app words never collides with `last_app_action` ---
    let app_word_blk = ServerBlock {
        run_id: "run-r10".into(),
        computer: "c1".into(),
        flow: "app-words".into(),
        version: "1".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "App Words Block",
            "options": ["done"],
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "ask_app_words",
                        "kind": "ask",
                        "title": "Choose",
                        "question": "Which?",
                        "who": "person",
                        "options": ["go_on", "work_on_it_again", "go_on_without_it"],
                        "routes": {
                            "go_on": { "end": "done" },
                            "work_on_it_again": { "goto": "ask_app_words" },
                            "go_on_without_it": { "end": "done" }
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
    };
    let mut drv = BlockDriver::with_piece_and_faults(
        &mut conn,
        1,
        tamma_workflows::blocks_v1::runner::RunnerFaults::none(),
    );
    let st_r10 = drv
        .init_or_resume_block(&app_word_blk, now)
        .unwrap()
        .unwrap();
    let (after_flow_opt, _, _) =
        BlockDriver::compute_transition_for_state(&app_word_blk, &st_r10, "work_on_it_again")
            .unwrap();
    assert_eq!(
        after_flow_opt.last_chosen_option.as_deref(),
        Some("work_on_it_again")
    );
    assert_eq!(after_flow_opt.last_app_action, None);
    let (after_app_route, _, _) = BlockDriver::compute_transition_for_app_route(
        &app_word_blk,
        &after_flow_opt,
        &json!({ "end": "done" }),
        "go_on_without_it",
    )
    .unwrap();
    // Flow option stays untouched while app action is recorded separately!
    assert_eq!(
        after_app_route.last_chosen_option.as_deref(),
        Some("work_on_it_again")
    );
    assert_eq!(
        after_app_route.last_app_action.as_deref(),
        Some("go_on_without_it")
    );

    // --- R2: `persist_app_card_for_outcome` writes authoritative cards for all app outcomes ---
    for outcome in [
        DriverOutcome::NeedsPointsCard {
            open_point_ids: vec!["p1".into()],
            partial_steps: vec!["b1/t1".into()],
        },
        DriverOutcome::NeedsFailedStepCard {
            stage_id: "b1/t1".into(),
            try_count: 3,
            last_reason: Some("timed out".into()),
        },
        DriverOutcome::CircleLimitReached,
        DriverOutcome::WhereBlockNumberMismatch {
            saved_number: 1,
            server_number: 3,
        },
        DriverOutcome::BriefTooLong {
            total_bytes: 99999,
            max_bytes: 40000,
            has_other_ai: false,
            account_id: None,
            model: None,
        },
        DriverOutcome::PreStartBlocked(PreStartDecision::ShowStartCard(StartCard::simple(
            "needs approval".into(),
            vec![StartCardButton::AllowOnce, StartCardButton::EndTheRun],
            false,
        ))),
        DriverOutcome::BlockedByGate(RestartDecision::WaitForOldAiCard { buttons: vec![] }),
    ] {
        let cid = service_ipc::persist_app_card_for_outcome(
            &mut conn,
            &app_word_blk,
            &outcome,
            &[],
            &[],
            true,
            now,
        )
        .unwrap();
        assert!(cid.is_some(), "R2: expected app card for {outcome:?}");
    }

    // --- R11b: `DaemonDriverPort::live_work_snapshot` hashes tracked files identically ---
    let mut dport = DaemonDriverPort::new(
        db_path.clone(),
        vec![secret_path_str],
        Box::new(FakeLoopExecutor::default()),
    );
    let stage = json!({ "stage_id": "ask", "reads": [] });
    let snap = dport
        .live_work_snapshot("run-t1", &stage)
        .expect("R11b: DaemonDriverPort must compute live digest over tracked files");
    let expected = service_ipc::compute_live_work_from_store_and_disk(
        &conn,
        "run-t1",
        &[],
        &[secret_file.to_string_lossy().into_owned()],
    )
    .unwrap()
    .unwrap();
    assert_eq!(snap.version, expected.0);
    assert_eq!(snap.digest, expected.1);
    assert!(open_points::list_points(&conn, "run-t1").is_ok());
}
