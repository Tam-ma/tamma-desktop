//! End-to-end integration tests for `blocks.v1` piece 1, PR 10:
//! - Verifies all 8 vendored reference server files match their exact SHA-256 checksums in
//!   `SERVER-HASH.txt` (zero unexpected files, byte-for-byte unmodified).
//! - Spawns the vendored reference server (`server.py`, piece 1) behind `http_wrapper.py` on
//!   `127.0.0.1:0` and drives the full 3-block flow `valid/two-steps-of-one-name.json` (`two-lists`)
//!   end-to-end through the REAL `tamma_brain_client::blocks_v1::BlocksV1Client` (including its
//!   strict single-place HTTP 200 parser), `BlockDriver`, SQLite persistence, and `observer::audit_transcript`
//!   with a deterministic fake AI port (zero secrets or live AI calls in CI).
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use tamma_brain_client::blocks_v1::{
    BlocksV1Client, RunsCallOutcome, RunsEndRequest, RunsReportRequest, RunsStartOutcome,
    RunsStartRequest, RunsWhereRequest, ServerBlocksSupport,
};
use tamma_brain_client::protocol::ActiveRunsRequest;
use tamma_workflows::blocks_v1::approvals::{self, CardAnswer, LiveWorkSnapshot, ShownCard};
use tamma_workflows::blocks_v1::choice_with_words;
use tamma_workflows::blocks_v1::driver::{
    self, BlockDriver, DriverOutcome, DriverPort, ReportSendOutcome, ReportTransportReply,
    ServerBlock,
};
use tamma_workflows::blocks_v1::observer;
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start::{self, PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState, ServerCapabilitiesState};
use tamma_workflows::blocks_v1::runner::{AiStepReply, RunnerFaults};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back;
use tamma_workflows::blocks_v1::who_checks;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn init_tables(conn: &Connection) {
    approvals::ensure_tables(conn).unwrap();
    choice_with_words::ensure_tables(conn).unwrap();
    safety::ensure_tables(conn).unwrap();
    one_move::ensure_tables(conn).unwrap();
    refusals::ensure_tables(conn).unwrap();
    open_points::ensure_tables(conn).unwrap();
    pre_start::ensure_tables(conn).unwrap();
    taken_back::ensure_tables(conn).unwrap();
    who_checks::ensure_tables(conn).unwrap();
    open_wish::ensure_tables(conn).unwrap();
    orchestrator_boundary::ensure_tables(conn).unwrap();
    step_progress::ensure_tables(conn).unwrap();
    restart_recovery::ensure_tables(conn).unwrap();
    driver::ensure_tables(conn).unwrap();
}

fn spawn_reference_http_server(flow_rel: &str) -> (ChildGuard, String) {
    let wrapper = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/blocks_v1_r18/http_wrapper.py");
    let python_candidates: &[&str] = if cfg!(windows) {
        &["python", "python3"]
    } else {
        &["python3", "python"]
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

fn server_block_from_wire(computer: &str, wire: &Value) -> ServerBlock {
    ServerBlock {
        run_id: wire["run_id"].as_str().unwrap().to_owned(),
        computer: computer.to_owned(),
        flow: wire["flow"].as_str().unwrap().to_owned(),
        version: wire["version"].as_str().unwrap().to_owned(),
        number: wire["number"].as_u64().unwrap(),
        definition: wire["definition"].clone(),
        parts: wire["parts"].as_object().cloned().unwrap_or_default(),
        settings: wire["settings"].as_object().cloned().unwrap_or_default(),
        texts: wire["texts"].as_object().cloned().unwrap_or_default(),
        ends_as_done: wire["ends_as_done"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        inputs: Map::new(),
        initial_state: wire["state"].as_object().cloned().unwrap_or_default(),
    }
}

struct FakeEndToEndPort {
    make_list_calls: usize,
    last_shown: Option<LiveWorkSnapshot>,
    saw_second_plan_in_write: bool,
    saw_changed_files_in_check: bool,
}

impl DriverPort for FakeEndToEndPort {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(PreStartInput {
            run_id: run_id.to_owned(),
            project_id: "proj-e2e".into(),
            step_id: stage["stage_id"].as_str().unwrap_or("s").to_owned(),
            work_kind: stage["work"].as_str().unwrap_or("write").to_owned(),
            is_orchestrator: false,
            step_allows_web: false,
            account_id: Some("acct-e2e".into()),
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

    fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
        true
    }

    fn live_work_snapshot(&mut self, _run_id: &str, _stage: &Value) -> Option<LiveWorkSnapshot> {
        self.last_shown.clone()
    }

    fn project_areas_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        Some("docs/, src/".into())
    }

    fn changed_files_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
        Some("docs/draft.md (modified)".into())
    }

    fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
        match stage["stage_id"].as_str().unwrap() {
            "make_list" => {
                self.make_list_calls += 1;
                let text = if self.make_list_calls == 1 {
                    "E2E_FIRST_PLAN_LIST".to_owned()
                } else {
                    "E2E_SECOND_PLAN_LIST".to_owned()
                };
                (
                    AiStepReply::Done {
                        text,
                        has_document: true,
                    },
                    Some("done".into()),
                )
            }
            "write" => {
                if brief.contains("E2E_SECOND_PLAN_LIST") && !brief.contains("E2E_FIRST_PLAN_LIST")
                {
                    self.saw_second_plan_in_write = true;
                }
                (
                    AiStepReply::Done {
                        text: "E2E_FINAL_TEXT".to_owned(),
                        has_document: true,
                    },
                    Some("done".into()),
                )
            }
            "check" => {
                if brief.contains("docs/draft.md (modified)") {
                    self.saw_changed_files_in_check = true;
                }
                (
                    AiStepReply::Done {
                        text: "E2E_CHECK_GOOD".to_owned(),
                        has_document: true,
                    },
                    Some("good".into()),
                )
            }
            other => panic!("unexpected task stage `{other}`"),
        }
    }

    fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
        self.last_shown = Some(LiveWorkSnapshot {
            version: card.shown_version,
            digest: card.shown_digest.clone(),
            open_points: card.open_points.clone(),
        });
        let choice = match stage["stage_id"].as_str().unwrap() {
            "ask_first" => "show",
            "ask_accept" => "take",
            other => panic!("unexpected ask stage `{other}`"),
        };
        driver::person_choice_answer(&card.question_id, choice, true)
    }

    fn run_look(&mut self, _stage: &Value) -> String {
        unreachable!()
    }

    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("E2E recorded final note".into(), "saved".into())
    }
}

#[test]
fn vendored_reference_server_files_match_sha256_manifest() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let server_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18/server");
    let manifest_raw = std::fs::read_to_string(server_dir.join("SERVER-HASH.txt")).unwrap();
    let mut expected: Vec<(String, String)> = Vec::new();
    for line in manifest_raw.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.split_whitespace();
        let digest = parts.next().unwrap().to_owned();
        let name = parts.next().unwrap().to_owned();
        expected.push((name, digest));
    }
    assert_eq!(
        expected.len(),
        8,
        "expected exactly 8 vendored server files"
    );
    let expected_names: std::collections::BTreeSet<String> =
        expected.iter().map(|(n, _)| n.clone()).collect();
    for entry in std::fs::read_dir(&server_dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "SERVER-HASH.txt" || name == "__pycache__" {
            continue;
        }
        assert!(
            expected_names.contains(&name),
            "unexpected file in vendored server dir: `{name}`"
        );
    }
    for (name, want_sha) in &expected {
        let bytes = std::fs::read(server_dir.join(name))
            .unwrap_or_else(|e| panic!("missing vendored server file `{name}`: {e}"));
        let got_sha = safety::sha256_hex(&bytes);
        assert_eq!(
            &got_sha, want_sha,
            "SHA-256 mismatch for vendored server file `{name}`"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_to_end_multi_block_flow_against_reference_server_over_http() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let (_guard, base_url) = spawn_reference_http_server("valid/two-steps-of-one-name.json");

    // Client configured with `supported_piece = 1` for this test harness while production
    // `SUPPORTED_BLOCKS_V1_PIECE` stays 0.
    let client = BlocksV1Client::new(&base_url, Some("reads_stages".into()), 1).unwrap();
    let support = client.probe_server_capabilities().await;
    assert_eq!(support, ServerBlocksSupport::Supported);

    let run_id = Uuid::new_v4().to_string();
    let computer_id = Uuid::new_v4().to_string();

    // 1. Start the multi-block flow through the real HTTP client + strict 200 parser.
    let start_out = client
        .start_run(
            &RunsStartRequest {
                run_id: run_id.clone(),
                computer: computer_id.clone(),
                flow: "two-lists".into(),
                inputs: json!({}),
            },
            false,
        )
        .await;
    let mut current_wire = match start_out {
        RunsStartOutcome::Block(b) => b,
        other => panic!("expected RunsStartOutcome::Block, got {other:?}"),
    };
    assert_eq!(current_wire["number"], 1);
    assert_eq!(current_wire["block"], "plan");

    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, &run_id, LocalRunState::Open, "t0").unwrap();
    let mut port = FakeEndToEndPort {
        make_list_calls: 0,
        last_shown: None,
        saw_second_plan_in_write: false,
        saw_changed_files_in_check: false,
    };

    let mut blocks_completed = 0usize;
    let mut final_ended: Option<String> = None;

    for step_idx in 0..8 {
        let block = server_block_from_wire(&computer_id, &current_wire);
        let block_id = block.definition["stage_id"].as_str().unwrap().to_owned();

        // Check `where` agrees with the current block number before driving it.
        let where_out = client
            .where_is_run(&RunsWhereRequest {
                run_id: run_id.clone(),
            })
            .await;
        match where_out {
            RunsCallOutcome::Ok(w) => {
                assert_eq!(w["number"], block.number);
                assert_eq!(w["block"], block_id);
            }
            other => panic!("expected RunsCallOutcome::Ok from where, got {other:?}"),
        }

        // Check `/v1/workflows/active` lists this open run mid-flight.
        let (_, active) = client
            .active_runs_fresh(&ActiveRunsRequest::default(), &computer_id)
            .await
            .unwrap();
        let active_runs = active
            .blocks_v1_runs
            .expect("open run must appear in blocks_v1_runs");
        assert!(active_runs.iter().any(|r| r["run_id"] == run_id));

        // Drive the block locally through `BlockDriver` and audit with `observer::audit_transcript`.
        let (report_json, observed) = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let out = drv
                .drive_block_to_report(
                    &block,
                    &mut port,
                    &[],
                    ServerCapabilitiesState::KnownWithBlocksV1,
                    true,
                    true,
                    32,
                    &format!("t{}", step_idx + 1),
                )
                .unwrap();
            let DriverOutcome::BlockReportReady { report_json, .. } = out else {
                panic!("expected BlockReportReady for `{block_id}`, got {out:?}");
            };
            let obs = drv.observed_events().to_vec();
            (report_json, obs)
        };
        assert!(observer::audit_transcript(&observed, &[]).is_empty());

        // Persist `report_in_flight` BEFORE the HTTP request leaves, then transmit via real
        // `BlocksV1Client` inside `send_saved_report`'s transport callback.
        let mut server_reply_json: Option<Value> = None;
        {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let sent = drv
                .send_saved_report(&run_id, &block_id, "t9", |payload| {
                    let req: RunsReportRequest = serde_json::from_str(payload).unwrap();
                    let resp = tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(client.report_block(&req))
                    });
                    match resp {
                        RunsCallOutcome::Ok(v) => {
                            server_reply_json = Some(v);
                            ReportTransportReply::Accepted
                        }
                        other => panic!("expected RunsCallOutcome::Ok from report, got {other:?}"),
                    }
                })
                .unwrap();
            assert_eq!(sent, ReportSendOutcome::Accepted);
            assert!(observer::audit_transcript(drv.observed_events(), &[]).is_empty());
        }
        let _ = report_json;
        blocks_completed += 1;

        let next_wire = server_reply_json.unwrap();
        if let Some(ended) = next_wire.get("ended").and_then(Value::as_str) {
            final_ended = Some(ended.to_owned());
            break;
        }
        current_wire = next_wire;
    }

    assert_eq!(blocks_completed, 3, "two-lists has 3 blocks");
    assert_eq!(port.make_list_calls, 2);
    assert_eq!(final_ended.as_deref(), Some("completed"));
    assert!(port.saw_second_plan_in_write);
    assert!(port.saw_changed_files_in_check);

    // 2. After completion: `where` returns `ended: "completed"`, repeated `start` returns
    //    `RunsStartOutcome::Ended`, and `/v1/workflows/active` no longer lists the finished run.
    let where_after = client
        .where_is_run(&RunsWhereRequest {
            run_id: run_id.clone(),
        })
        .await;
    match where_after {
        RunsCallOutcome::Ok(w) => assert_eq!(w["ended"], "completed"),
        other => panic!("expected ended where reply, got {other:?}"),
    }

    let repeated_start = client
        .start_run(
            &RunsStartRequest {
                run_id: run_id.clone(),
                computer: computer_id.clone(),
                flow: "two-lists".into(),
                inputs: json!({}),
            },
            true,
        )
        .await;
    match repeated_start {
        RunsStartOutcome::Ended(v) => assert_eq!(v["ended"], "completed"),
        other => panic!("expected RunsStartOutcome::Ended after completion, got {other:?}"),
    }

    let (_, active_after) = client
        .active_runs_fresh(&ActiveRunsRequest::default(), &computer_id)
        .await
        .unwrap();
    let remaining = active_after.blocks_v1_runs.unwrap_or_default();
    assert!(!remaining.iter().any(|r| r["run_id"] == run_id));

    // 3. Start a second run and cancel it through `/v1/runs/end`; repeated `start` then returns
    //    `RunsStartOutcome::Ended` with `ended: "cancelled"`.
    let cancel_run_id = Uuid::new_v4().to_string();
    let started2 = client
        .start_run(
            &RunsStartRequest {
                run_id: cancel_run_id.clone(),
                computer: computer_id.clone(),
                flow: "two-lists".into(),
                inputs: json!({}),
            },
            false,
        )
        .await;
    assert!(matches!(started2, RunsStartOutcome::Block(_)));
    let ended2 = client
        .end_run(&RunsEndRequest {
            run_id: cancel_run_id.clone(),
        })
        .await;
    match ended2 {
        RunsCallOutcome::Ok(v) => assert_eq!(v["ended"], "cancelled"),
        other => panic!("expected cancelled end reply, got {other:?}"),
    }
    let repeated_cancel = client
        .start_run(
            &RunsStartRequest {
                run_id: cancel_run_id,
                computer: computer_id,
                flow: "two-lists".into(),
                inputs: json!({}),
            },
            true,
        )
        .await;
    match repeated_cancel {
        RunsStartOutcome::Ended(v) => assert_eq!(v["ended"], "cancelled"),
        other => panic!("expected RunsStartOutcome::Ended after cancel, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_to_end_via_real_blocks_v1_answer_with_file_change_and_stop_it_with_state() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let (_guard, base_url) = spawn_reference_http_server("valid/two-steps-of-one-name.json");
    let client = BlocksV1Client::new(&base_url, Some("reads_stages".into()), 1).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("workflows.sqlite");
    let draft_file = tmp.path().join("live-draft.md");
    std::fs::write(&draft_file, "Initial draft on disk").unwrap();
    let tracked = vec![draft_file.to_string_lossy().into_owned()];

    let cfg = tamma_workflows::WorkflowsConfig::new(
        tmp.path().to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let wf = tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();

    let run_id = Uuid::new_v4().to_string();
    let computer_id = Uuid::new_v4().to_string();
    let start_out = client
        .start_run(
            &RunsStartRequest {
                run_id: run_id.clone(),
                computer: computer_id.clone(),
                flow: "two-lists".into(),
                inputs: json!({}),
            },
            false,
        )
        .await;
    let mut current_wire = match start_out {
        RunsStartOutcome::Block(b) => b,
        other => panic!("expected RunsStartOutcome::Block, got {other:?}"),
    };
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, &run_id, LocalRunState::Open, "t0").unwrap();
    }

    let mut port = FakeEndToEndPort {
        make_list_calls: 0,
        last_shown: None,
        saw_second_plan_in_write: false,
        saw_changed_files_in_check: false,
    };
    let mut mutated_once = false;
    let mut blocks_completed = 0usize;
    let mut final_ended: Option<String> = None;

    for blk_idx in 0..8 {
        let block = server_block_from_wire(&computer_id, &current_wire);
        let block_id = block.definition["stage_id"].as_str().unwrap().to_owned();
        let report_json = loop {
            let step_out = {
                let mut conn = Connection::open(&db_path).unwrap();
                let mut drv =
                    BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
                let mut st = drv.init_or_resume_block(&block, "t0").unwrap().unwrap();
                drv.step_once_interactive(
                    &block,
                    &mut st,
                    &mut port,
                    &tracked,
                    &[],
                    ServerCapabilitiesState::KnownWithBlocksV1,
                    true,
                    true,
                    &format!("t{blk_idx}"),
                )
                .unwrap()
            };
            match step_out {
                DriverOutcome::Stepped { .. } => continue,
                DriverOutcome::WaitingForCard {
                    mut card_id,
                    question_id,
                } => {
                    let choice = if question_id.contains("first") || question_id == "ask_first" {
                        "show"
                    } else {
                        "take"
                    };
                    // Change the real on-disk file once before a `yes` (`take`) to prove
                    // `void_reask` returns `new_card_id` and `yes` on `new_card_id` succeeds!
                    if choice == "take" && !mutated_once {
                        mutated_once = true;
                        std::fs::write(&draft_file, "Outside edit before yes!").unwrap();
                        let reask = wf
                            .blocks_v1_answer(json!({
                                "card_id": card_id,
                                "button_id": choice,
                            }))
                            .unwrap();
                        assert_eq!(reask["status"], "void_reask");
                        card_id = reask["new_card_id"].as_str().unwrap().to_owned();
                    }
                    let ans = wf
                        .blocks_v1_answer(json!({
                            "card_id": card_id,
                            "button_id": choice,
                        }))
                        .unwrap();
                    assert_eq!(
                        ans["status"], "accepted",
                        "real blocks_v1.answer failed for `{question_id}` / `{choice}`: {ans}"
                    );
                }
                DriverOutcome::BlockReportReady { report_json, .. } => break report_json,
                other => panic!("unexpected interactive outcome: {other:?}"),
            }
        };
        let _ = report_json;
        let mut server_reply_json: Option<Value> = None;
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let sent = drv
                .send_saved_report(&run_id, &block_id, "t9", |payload| {
                    let req: RunsReportRequest = serde_json::from_str(payload).unwrap();
                    let resp = tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(client.report_block(&req))
                    });
                    match resp {
                        RunsCallOutcome::Ok(v) => {
                            server_reply_json = Some(v);
                            ReportTransportReply::Accepted
                        }
                        other => panic!("expected Ok report reply, got {other:?}"),
                    }
                })
                .unwrap();
            assert_eq!(sent, ReportSendOutcome::Accepted);
        }
        blocks_completed += 1;
        let next_wire = server_reply_json.unwrap();
        if let Some(ended) = next_wire.get("ended").and_then(Value::as_str) {
            final_ended = Some(ended.to_owned());
            break;
        }
        current_wire = next_wire;
    }

    assert!(mutated_once, "must exercise on-disk file change before yes");
    assert_eq!(blocks_completed, 3);
    assert_eq!(final_ended.as_deref(), Some("completed"));

    // Now start a second run with non-empty fields in local driver `state`, trigger `late_no`
    // after step started, click `"Stop it"` via `blocks_v1_answer`, and verify the REAL vendored
    // `server.py` accepts the resulting `stopped` report (which carries `"state": {}`) with
    // HTTP 200 `ended: "stopped"`!
    let stop_run_id = Uuid::new_v4().to_string();
    let started_stop = client
        .start_run(
            &RunsStartRequest {
                run_id: stop_run_id.clone(),
                computer: computer_id.clone(),
                flow: "two-lists".into(),
                inputs: json!({}),
            },
            false,
        )
        .await;
    let stop_wire = match started_stop {
        RunsStartOutcome::Block(b) => b,
        other => panic!("expected Block, got {other:?}"),
    };
    let stop_blk = server_block_from_wire(&computer_id, &stop_wire);
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, &stop_run_id, LocalRunState::Open, "t0")
            .unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let mut st = drv.init_or_resume_block(&stop_blk, "t0").unwrap().unwrap();
        st.state
            .insert("extra_local_field".into(), json!("value-1"));
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();
    }
    let cid = wf
        .blocks_v1_open_card(tamma_workflows::blocks_v1::service_ipc::OpenCardSpec {
            card_id: "card-stop-1".into(),
            run_id: stop_run_id.clone(),
            card_kind: "flow_question".into(),
            question_id: "ask_first".into(),
            step_id: "plan/ask_first".into(),
            computer: computer_id.clone(),
            flow: "two-lists".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![tamma_workflows::blocks_v1::service_ipc::SavedCardButton {
                id: "show".into(),
                is_yes: false,
                is_no: false,
                is_handover: false,
                takes_words: "none".into(),
                next_step: "make_list".into(),
                app_word: "Goes on".into(),
                label: "Goes on".into(),
            }],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": cid, "button_id": "show" }))
            .unwrap()["status"],
        "accepted"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        let mut st = one_move::load_state(&conn, &stop_run_id).unwrap();
        st.begun = one_move::BegunState::ReportMayHaveGoneOut {
            block_id: "plan".into(),
        };
        one_move::save_state(&conn, &st, "t1").unwrap();
    }
    let late = wf
        .blocks_v1_late_no(json!({ "run_id": stop_run_id }))
        .unwrap();
    assert_eq!(late["outcome"], "held_for_person_decision");
    let late_cid = late["card_id"].as_str().unwrap().to_owned();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": late_cid, "button_id": "stop_it" }))
            .unwrap()["status"],
        "action_applied"
    );
    let stopped_payload = {
        let conn = Connection::open(&db_path).unwrap();
        let st = one_move::load_state(&conn, &stop_run_id).unwrap();
        st.pending_report.expect("stopped report must be saved")
    };
    let stopped_req: RunsReportRequest = serde_json::from_str(&stopped_payload).unwrap();
    assert_eq!(stopped_req.result, "stopped");
    assert_eq!(stopped_req.state, json!({}));
    match client.report_block(&stopped_req).await {
        RunsCallOutcome::Ok(v) => assert_eq!(v["ended"], "stopped"),
        other => panic!("server.py must accept stopped report with empty state, got {other:?}"),
    }
}

fn post_wrapper_fault(base_url: &str, body: &Value) {
    use std::io::{Read, Write};
    let addr = base_url
        .strip_prefix("http://")
        .expect("wrapper URL must start with http://");
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    let payload = body.to_string();
    let req = format!(
        "POST /__test/fault HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    let _ = stream.read_to_string(&mut resp);
    assert!(
        resp.starts_with("HTTP/1.0 200") || resp.starts_with("HTTP/1.1 200"),
        "expected 200 from /__test/fault, got `{resp}`"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_faults_lost_report_reply_restart_between_save_and_send_and_where_mismatch() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let (_guard, base_url) = spawn_reference_http_server("valid/two-steps-of-one-name.json");
    let client = BlocksV1Client::new(&base_url, Some("reads_stages".into()), 1).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("faults.sqlite");
    {
        let conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
    }

    let run_id = Uuid::new_v4().to_string();
    let computer_id = Uuid::new_v4().to_string();
    let started = client
        .start_run(
            &RunsStartRequest {
                run_id: run_id.clone(),
                computer: computer_id.clone(),
                flow: "two-lists".into(),
                inputs: json!({}),
            },
            false,
        )
        .await;
    let blk1_wire = match started {
        RunsStartOutcome::Block(b) => b,
        other => panic!("expected Block, got {other:?}"),
    };
    let blk1 = server_block_from_wire(&computer_id, &blk1_wire);
    let blk1_id = blk1.definition["stage_id"].as_str().unwrap().to_owned();

    // 1. Drive block 1 to saved report, then simulate APP RESTART (close & reopen SQLite)
    //    between saving the report and sending it!
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, &run_id, LocalRunState::Open, "t0").unwrap();
        let mut port = FakeEndToEndPort {
            make_list_calls: 0,
            last_shown: None,
            saw_second_plan_in_write: false,
            saw_changed_files_in_check: false,
        };
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &blk1,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                32,
                "t1",
            )
            .unwrap();
        assert!(matches!(out, DriverOutcome::BlockReportReady { .. }));
    }

    // 2. Inject a 502 HTML gateway page -> client returns `RetryAskAgain` (NEVER `Refused`!).
    post_wrapper_fault(
        &base_url,
        &json!({
            "next_report_raw": {
                "status": 502,
                "content_type": "text/html",
                "body": "<html><body>502 Bad Gateway</body></html>"
            }
        }),
    );
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .send_saved_report(&run_id, &blk1_id, "t2", |payload| {
                let req: RunsReportRequest = serde_json::from_str(payload).unwrap();
                let resp = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(client.report_block(&req))
                });
                assert!(
                    matches!(resp, RunsCallOutcome::RetryAskAgain { .. }),
                    "502 HTML page must map to RetryAskAgain, got {resp:?}"
                );
                ReportTransportReply::NoAnswerOrRetry
            })
            .unwrap();
        assert_eq!(out, ReportSendOutcome::LeftInFlight);
    }

    // 3. Inject a LOST REPORT REPLY (server.py accepts block 1 report, then wrapper drops the
    //    socket before writing HTTP response) -> `RetryAskAgain` -> verify server ALREADY
    //    advanced to block 2 via `where` -> app keeps `report_in_flight` across restart ->
    //    resending the EXACT same report returns block 2 idempotently!
    post_wrapper_fault(&base_url, &json!({ "drop_next_report_reply": true }));
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .send_saved_report(&run_id, &blk1_id, "t3", |payload| {
                let req: RunsReportRequest = serde_json::from_str(payload).unwrap();
                let resp = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(client.report_block(&req))
                });
                assert!(
                    matches!(resp, RunsCallOutcome::RetryAskAgain { .. }),
                    "dropped socket must map to RetryAskAgain, got {resp:?}"
                );
                ReportTransportReply::NoAnswerOrRetry
            })
            .unwrap();
        assert_eq!(out, ReportSendOutcome::LeftInFlight);
    }
    // Independently verify `server.py` ALREADY accepted block 1 and advanced to block 2 before
    // the reply was dropped!
    match client
        .where_is_run(&RunsWhereRequest {
            run_id: run_id.clone(),
        })
        .await
    {
        RunsCallOutcome::Ok(w) => assert_eq!(
            w["number"], 2,
            "server must have already advanced to block 2 before dropping the HTTP reply"
        ),
        other => panic!("expected Ok where after dropped report reply, got {other:?}"),
    }

    // Reopen SQLite (second restart) and resend the exact same saved report -> server returns
    // block 2 idempotently!
    let mut blk2_wire: Option<Value> = None;
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .send_saved_report(&run_id, &blk1_id, "t4", |payload| {
                let req: RunsReportRequest = serde_json::from_str(payload).unwrap();
                let resp = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(client.report_block(&req))
                });
                match resp {
                    RunsCallOutcome::Ok(v) => {
                        blk2_wire = Some(v);
                        ReportTransportReply::Accepted
                    }
                    other => panic!("idempotent report resend must succeed, got {other:?}"),
                }
            })
            .unwrap();
        assert_eq!(out, ReportSendOutcome::Accepted);
    }
    let blk2 = server_block_from_wire(&computer_id, blk2_wire.as_ref().unwrap());
    assert_eq!(blk2.number, 2);

    // 4. Inject a mismatched block number (99) in `where` -> `init_or_resume_where_block`
    //    returns `WhereBlockNumberMismatch`, does NOT end the run, and keeps local work intact!
    post_wrapper_fault(&base_url, &json!({ "override_next_where_number": 99 }));
    let where_wire = match client
        .where_is_run(&RunsWhereRequest {
            run_id: run_id.clone(),
        })
        .await
    {
        RunsCallOutcome::Ok(v) => v,
        other => panic!("expected Ok where reply, got {other:?}"),
    };
    let mismatched_blk = server_block_from_wire(&computer_id, &where_wire);
    assert_eq!(mismatched_blk.number, 99);
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        // Initialize block 2 locally first, then hand the mismatched `where` block (number 99).
        let _ = drv.init_or_resume_block(&blk2, "t5").unwrap().unwrap();
        let where_res = drv.init_or_resume_block(&mismatched_blk, "t6").unwrap();
        assert!(
            matches!(
                where_res,
                Err(DriverOutcome::WhereBlockNumberMismatch {
                    saved_number: 2,
                    server_number: 99,
                })
            ),
            "expected WhereBlockNumberMismatch, got {where_res:?}"
        );
        // Run MUST remain Open (never auto-ended on mismatch!).
        assert_eq!(
            restart_recovery::get_local_run_state(&conn, &run_id).unwrap(),
            Some(LocalRunState::Open)
        );
    }

    // 5. `409 not_this_step` and `409 already_answered` map to `RunsCallOutcome::AskWhere`.
    for code in ["not_this_step", "already_answered"] {
        post_wrapper_fault(
            &base_url,
            &json!({
                "next_report_raw": {
                    "status": 409,
                    "content_type": "application/json",
                    "body": format!(r#"{{"code":"{code}"}}"#)
                }
            }),
        );
        let res = client
            .report_block(&RunsReportRequest {
                computer: computer_id.clone(),
                run_id: run_id.clone(),
                flow: "two-lists".into(),
                version: "1.0.0".into(),
                block: "plan".into(),
                number: 1,
                result: "done".into(),
                state: json!({}),
            })
            .await;
        assert_eq!(res, RunsCallOutcome::AskWhere { code: code.into() });
    }
}
