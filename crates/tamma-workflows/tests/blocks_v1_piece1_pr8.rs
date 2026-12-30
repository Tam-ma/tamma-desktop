//! Integration tests for `blocks.v1` piece 1, PR 8 (`BlockDriver`):
//! - Full playback of ALL 6 piece-1 `valid/` flows and ALL 85 piece-1 `held/` flows (91 flows
//!   total) through `BlockDriver::drive_block_to_report` with a deterministic mock `DriverPort`,
//!   verified strictly by `observer::audit_transcript` (zero violations)
//! - File-backed SQLite mid-block restart recovery (`init_or_resume_block` resumes exact frame,
//!   stage, loops, and state after closing and reopening DB, requiring `where` first)
//! - Loop counters, `if` conditions, `set`/`reset`, `look`, and `record` (preserving undelivered
//!   person words)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::{json, Map, Value};

use tamma_workflows::blocks_v1::approvals::{self, CardAnswer, LiveWorkSnapshot, ShownCard};
use tamma_workflows::blocks_v1::choice_with_words::{self, WordsRequirement};
use tamma_workflows::blocks_v1::driver::{
    self, BlockDriver, DriverOutcome, DriverPort, ReportSendOutcome, ReportTransportReply,
    ServerBlock,
};
use tamma_workflows::blocks_v1::observer::{self, ObservedEvent, ObserverViolation};
use tamma_workflows::blocks_v1::one_move::{self, BegunState, OutboundAction};
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ProgramVerification, StartCardButton,
};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{
    self, LocalRunState, RestartDecision, ServerCapabilitiesState,
};
use tamma_workflows::blocks_v1::runner::{AiStepReply, RunnerFaults};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back;
use tamma_workflows::blocks_v1::validator;
use tamma_workflows::blocks_v1::who_checks;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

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

/// Deterministic mock port that picks the first non-failure/non-stop option declared on each stage
/// so every piece-1 flow walks its real stages, routes, loops, and sub-parts to a block report.
#[derive(Default)]
struct HappyMockPort {
    last_shown: Option<LiveWorkSnapshot>,
}

impl HappyMockPort {
    fn pick_option(stage: &Value) -> String {
        let opts: Vec<&str> = stage
            .get("options")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let no_opt = stage.get("no").and_then(Value::as_str);
        for &o in &opts {
            if !matches!(
                o,
                "failed" | "blocked" | "not_allowed" | "stopped" | "stop" | "a_part"
            ) && Some(o) != no_opt
            {
                return o.to_owned();
            }
        }
        opts.first().copied().unwrap_or("done").to_owned()
    }
}

fn test_pre_start(run_id: &str, stage: &Value) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-test".into(),
        step_id: stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("step")
            .to_owned(),
        work_kind: stage
            .get("work")
            .and_then(Value::as_str)
            .unwrap_or("write")
            .to_owned(),
        is_orchestrator: false,
        step_allows_web: false,
        account_id: Some("acct-test".into()),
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
    }
}

impl DriverPort for HappyMockPort {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        Some(test_pre_start(run_id, stage))
    }

    fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
        true
    }

    fn live_work_snapshot(&mut self, _run_id: &str, _stage: &Value) -> Option<LiveWorkSnapshot> {
        self.last_shown.clone()
    }

    fn run_task(&mut self, stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        let opt = Self::pick_option(stage);
        (
            AiStepReply::Done {
                text: format!("completed {}", stage["stage_id"]),
                has_document: true,
            },
            Some(opt),
        )
    }

    fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
        self.last_shown = Some(LiveWorkSnapshot {
            version: card.shown_version,
            digest: card.shown_digest.clone(),
            open_points: card.open_points.clone(),
        });
        let opt = Self::pick_option(stage);
        let no_opt = stage.get("no").and_then(Value::as_str);
        driver::person_choice_answer(&card.question_id, &opt, Some(opt.as_str()) != no_opt)
    }

    fn run_look(&mut self, stage: &Value) -> String {
        Self::pick_option(stage)
    }

    fn run_record(&mut self, stage: &Value) -> (String, String) {
        (
            format!("recorded note for {}", stage["stage_id"]),
            Self::pick_option(stage),
        )
    }
}

fn block_from_flow(run_id: &str, flow: &Value, block_idx: usize) -> Option<ServerBlock> {
    let stages = flow.get("stages")?.as_array()?;
    let def = stages.get(block_idx)?.clone();
    // Skip non-block top-level entries if any.
    def.pointer("/inside/stages/0/stage_id")?;

    let parts = flow
        .get("parts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let settings = flow
        .get("settings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let texts = flow
        .get("texts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let ends_as_done: Vec<String> = flow
        .get("says_done")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let mut initial_state = Map::new();
    if let Some(st_defs) = def.get("state").and_then(Value::as_object) {
        for (k, v) in st_defs {
            if let Some(default_val) = v.get("default") {
                initial_state.insert(k.clone(), default_val.clone());
            }
        }
    }

    Some(ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-test".into(),
        flow: flow
            .get("workflow_id")
            .and_then(Value::as_str)
            .unwrap_or("sample")
            .to_owned(),
        version: "1.0.0".into(),
        number: (block_idx as u64) + 1,
        definition: def,
        parts,
        settings,
        texts,
        ends_as_done,
        inputs: Map::new(),
        initial_state,
    })
}

#[test]
fn driver_plays_all_91_piece_1_valid_and_held_flows_with_zero_observer_violations() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");
    let secrets = vec!["driver-secret-404".to_owned()];

    let mut valid_played = 0usize;
    let mut held_played = 0usize;

    for folder in ["valid", "held"] {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(root.join(folder))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        entries.sort();

        for path in entries {
            let raw: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let flow = raw.get("flow").unwrap_or(&raw);
            if validator::validate_flow_for_piece(flow, 1).is_err() {
                continue;
            }

            let run_id = format!(
                "drv-{}-{}",
                folder,
                path.file_stem().unwrap().to_string_lossy()
            );
            let mut conn = Connection::open_in_memory().unwrap();
            init_tables(&conn);
            restart_recovery::upsert_local_run(&mut conn, &run_id, LocalRunState::Open, "t0")
                .unwrap();

            let num_blocks = flow
                .get("stages")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            assert!(
                num_blocks > 0,
                "piece-1 flow {} must have at least one block",
                path.display()
            );
            let mut blocks_reported = 0usize;
            let mut port = HappyMockPort::default();
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            for block_idx in 0..num_blocks {
                let block = block_from_flow(&run_id, flow, block_idx).unwrap_or_else(|| {
                    panic!(
                        "failed to convert block {block_idx} of piece-1 flow {}",
                        path.display()
                    )
                });
                let block_id = block.definition["stage_id"]
                    .as_str()
                    .unwrap_or("b")
                    .to_owned();
                let outcome = drv
                    .drive_block_to_report(
                        &block,
                        &mut port,
                        &secrets,
                        ServerCapabilitiesState::KnownWithBlocksV1,
                        true,
                        true,
                        64,
                        "t1",
                    )
                    .unwrap();
                match outcome {
                    DriverOutcome::BlockReportReady { .. } => {
                        let sent = drv
                            .send_saved_report(&run_id, &block_id, "t2", |_| {
                                ReportTransportReply::Accepted
                            })
                            .unwrap();
                        assert_eq!(sent, ReportSendOutcome::Accepted);
                        blocks_reported += 1;
                    }
                    other => panic!(
                        "expected BlockReportReady for {} block {}, got {other:?}",
                        path.display(),
                        block_idx
                    ),
                }
            }
            assert_eq!(
                blocks_reported,
                num_blocks,
                "every block of {} must report and be accepted",
                path.display()
            );
            assert!(
                observer::audit_transcript(drv.observed_events(), &secrets).is_empty(),
                "observer violation while playing {}",
                path.display()
            );

            if folder == "valid" {
                valid_played += 1;
            } else {
                held_played += 1;
            }
        }
    }

    assert_eq!(valid_played, 6, "all 6 piece-1 valid flows must play");
    assert_eq!(held_played, 85, "all 85 piece-1 held flows must play");
}

#[test]
fn driver_walks_loops_if_set_reset_look_record_and_resumes_cleanly_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("driver_restart.sqlite");

    let mut loop_settings = Map::new();
    loop_settings.insert("max_retries".into(), json!({ "default": 2 }));

    // Custom block exercising: look -> record -> loop counter (max via setting) -> set state -> if -> task -> end.
    let block = ServerBlock {
        run_id: "run-loop".into(),
        computer: "comp-1".into(),
        flow: "loop-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "main_block",
            "options": ["done", "stopped"],
            "routes": {
                "done": { "end": "completed" },
                "stopped": { "end": "stopped" }
            },
            "state": {
                "checked": { "type": "bool", "default": false }
            },
            "inside": {
                "loops": {
                    "retries": { "max": { "setting": "max_retries" } }
                },
                "stages": [
                    {
                        "stage_id": "s_look",
                        "kind": "look",
                        "options": ["ok"],
                        "routes": {
                            "ok": { "goto": "s_record", "set": { "checked": true } }
                        }
                    },
                    {
                        "stage_id": "s_record",
                        "kind": "record",
                        "brief": "Record local note",
                        "options": ["saved"],
                        "routes": {
                            "saved": {
                                "loop": "retries",
                                "goto": "s_look",
                                "else": {
                                    "if": { "field": "checked", "is": true },
                                    "then": { "goto": "s_task", "reset": ["retries"] },
                                    "else": { "end": "stopped" }
                                }
                            }
                        }
                    },
                    {
                        "stage_id": "s_task",
                        "kind": "task",
                        "work": "write",
                        "partly": [],
                        "brief": "Final task",
                        "allowed_tools": ["read"],
                        "options": ["done", "not_allowed"],
                        "routes": {
                            "done": { "end": "done" },
                            "not_allowed": { "end": "stopped" }
                        }
                    }
                ]
            }
        }),
        parts: Map::new(),
        settings: loop_settings,
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };

    // Session 1: queue person words, run 2 steps (look + record), then close DB to simulate restart!
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-loop", LocalRunState::Open, "t0")
            .unwrap();
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-loop",
            "pw-1",
            "q-0",
            "go",
            false,
            WordsRequirement::MayStayEmpty,
            Some("keep it concise"),
            approvals::Answerer::Person,
            false,
            &[],
            "t0",
        )
        .unwrap();

        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let mut st = drv.init_or_resume_block(&block, "t1").unwrap().unwrap();
        let mut port = HappyMockPort::default();

        let s1 = drv
            .step_once(
                &block,
                &mut st,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
            )
            .unwrap();
        assert_eq!(
            s1,
            DriverOutcome::Stepped {
                next_stage_id: "s_record".into()
            }
        );

        let s2 = drv
            .step_once(
                &block,
                &mut st,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t2",
            )
            .unwrap();
        assert_eq!(
            s2,
            DriverOutcome::Stepped {
                next_stage_id: "s_look".into()
            }
        );
        // `look` and `record` MUST NOT consume undelivered person words!
        assert_eq!(
            choice_with_words::undelivered_words(&conn, "run-loop")
                .unwrap()
                .len(),
            1
        );
    }

    // Session 2 (after restart): before `where` is checked, driver blocks with AskWhereFirst;
    // once `where` is checked, driver resumes at `s_look` with loop count = 1, finishes loop,
    // resets counter, runs `s_task`, and produces `BlockReportReady`.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut port = HappyMockPort::default();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());

        let blocked = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                false,
                true,
                32,
                "t3",
            )
            .unwrap();
        assert_eq!(
            blocked,
            DriverOutcome::BlockedByGate(RestartDecision::AskWhereFirst)
        );

        let finished = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                32,
                "t4",
            )
            .unwrap();
        let DriverOutcome::BlockReportReady {
            result,
            report_json,
            ..
        } = finished
        else {
            panic!("expected BlockReportReady, got {finished:?}");
        };
        assert_eq!(result, "done");
        let parsed: Value = serde_json::from_str(&report_json).unwrap();
        assert_eq!(parsed["state"]["checked"], json!(true));
        assert!(observer::audit_transcript(drv.observed_events(), &[]).is_empty());
        drop(drv);
        // Durable record notes from all 3 visits to `s_record` are preserved oldest-first.
        assert_eq!(
            step_progress::list_record_notes_oldest_first(&conn, "run-loop")
                .unwrap()
                .len(),
            3
        );
    }
}

#[test]
fn driver_persists_report_in_flight_before_sending_and_planted_fault_is_caught_by_observer() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("in_flight_order.sqlite");

    let block = ServerBlock {
        run_id: "run-inf".into(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "s1",
                    "kind": "look",
                    "options": ["ok"],
                    "routes": { "ok": { "end": "done" } }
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

    // 1. Drive block to report, then persist `report_in_flight = true` BEFORE sending, and close DB.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-inf", LocalRunState::Open, "t0")
            .unwrap();
        let mut port = HappyMockPort::default();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                16,
                "t1",
            )
            .unwrap();
        assert!(matches!(out, DriverOutcome::BlockReportReady { .. }));

        // Mark in-flight on disk before sending, then simulate crash between write and send.
        let marked = one_move::mark_report_in_flight(&mut conn, "run-inf", "b1", "t2").unwrap();
        assert!(marked.is_some());
    }

    // 2. Reopen DB between write and send: `report_in_flight` survived on disk and blocks new work.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let st = one_move::load_state(&conn, "run-inf").unwrap();
        assert!(st.report_in_flight);
        assert_eq!(
            st.begun,
            BegunState::ReportMayHaveGoneOut {
                block_id: "b1".into()
            }
        );

        // Now driver sends and gets no answer (crash between send and answer).
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let send_out = drv
            .send_saved_report("run-inf", "b1", "t3", |payload| {
                assert!(payload.contains("\"run_id\":\"run-inf\""));
                ReportTransportReply::NoAnswerOrRetry
            })
            .unwrap();
        assert_eq!(send_out, ReportSendOutcome::LeftInFlight);
        assert!(observer::audit_transcript(drv.observed_events(), &[]).is_empty());
    }

    // 3. Reopen DB between send and answer: report is still in flight; then retry succeeds.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let st = one_move::load_state(&conn, "run-inf").unwrap();
        assert!(st.report_in_flight);
        assert!(st.pending_report.is_some());

        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let send_out = drv
            .send_saved_report("run-inf", "b1", "t4", |_| ReportTransportReply::Accepted)
            .unwrap();
        assert_eq!(send_out, ReportSendOutcome::Accepted);
        assert!(observer::audit_transcript(drv.observed_events(), &[]).is_empty());

        let cleared = one_move::load_state(&conn, "run-inf").unwrap();
        assert!(!cleared.report_in_flight);
        assert!(cleared.pending_report.is_none());
    }

    // 4. Planted fault: "sent first, written afterwards" MUST be caught by the outside observer!
    {
        let mut conn = Connection::open_in_memory().unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-fault", LocalRunState::Open, "t0")
            .unwrap();
        one_move::save_pending_report(&mut conn, "run-fault", r#"{"result":"done"}"#, "t1")
            .unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(
            &mut conn,
            1,
            RunnerFaults {
                send_report_before_persisting_in_flight: true,
                ..RunnerFaults::none()
            },
        );
        let _ = drv
            .send_saved_report("run-fault", "b1", "t2", |_| ReportTransportReply::Accepted)
            .unwrap();
        assert_eq!(
            observer::audit_transcript(drv.observed_events(), &[]),
            vec![ObserverViolation::ReportSentBeforePersistingInFlight {
                run_id: "run-fault".into()
            }]
        );
    }
}

#[test]
fn stop_button_vs_late_no_stop_it_and_unreadable_refusals_card_through_driver() {
    let tmp = tempfile::tempdir().unwrap();

    // Case A: Stop button -> ONLY `SendEnd` from every entry point (one_move, restart_recovery, driver).
    let db_stop = tmp.path().join("stop_btn.sqlite");
    {
        let mut conn = Connection::open(&db_stop).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-btn", LocalRunState::Open, "t0")
            .unwrap();
        one_move::save_pending_report(&mut conn, "run-btn", r#"{"result":"ready"}"#, "t1").unwrap();
        one_move::record_person_stop(&mut conn, "run-btn", "t2").unwrap();
    }
    {
        let mut conn = Connection::open(&db_stop).unwrap();
        let st = one_move::load_state(&conn, "run-btn").unwrap();
        assert_eq!(one_move::next_outbound_action(&st), OutboundAction::SendEnd);
        assert_eq!(
            restart_recovery::decide_after_restart(
                &mut conn,
                "run-btn",
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
            )
            .unwrap(),
            RestartDecision::SendEnd
        );
    }

    // Case B: Late-no "Stop it" -> `SendStoppedReport` from every entry point (one_move, restart_recovery).
    let db_late = tmp.path().join("late_stop.sqlite");
    {
        let mut conn = Connection::open(&db_late).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-late", LocalRunState::Open, "t0")
            .unwrap();
        one_move::save_pending_report(&mut conn, "run-late", r#"{"result":"ready"}"#, "t1")
            .unwrap();
        one_move::mark_report_in_flight(&mut conn, "run-late", "b1", "t1b").unwrap();
        one_move::apply_late_no(&mut conn, "run-late", Some("q1"), "t2").unwrap();
        one_move::record_late_no_stop_it(
            &mut conn,
            "run-late",
            r#"{"run_id":"run-late","block":"b1","number":1,"result":"stopped","state":{}}"#,
            "t3",
        )
        .unwrap();
    }
    {
        let mut conn = Connection::open(&db_late).unwrap();
        let st = one_move::load_state(&conn, "run-late").unwrap();
        assert_eq!(
            one_move::next_outbound_action(&st),
            OutboundAction::SendStoppedReport
        );
        assert_eq!(
            restart_recovery::decide_after_restart(
                &mut conn,
                "run-late",
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
            )
            .unwrap(),
            RestartDecision::SendStoppedReport
        );
        // Because `"ready"` was ALREADY in flight when "Stop it" was pressed, the same in-flight
        // `"ready"` report goes out until accepted, and `late_no_stop_pressed` STAYS true so
        // `"stopped"` is sent for the block open next.
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let sent_first = drv
            .send_saved_report("run-late", "b1", "t4", |payload| {
                let parsed: Value = serde_json::from_str(payload).unwrap();
                assert_eq!(parsed["result"], "ready");
                ReportTransportReply::Accepted
            })
            .unwrap();
        assert_eq!(sent_first, ReportSendOutcome::Accepted);
        drop(drv);
        let mid = one_move::load_state(&conn, "run-late").unwrap();
        assert_eq!(
            one_move::next_outbound_action(&mid),
            OutboundAction::SendStoppedReport
        );
        // Now save & send `"stopped"` for the open block; once accepted, it clears completely.
        one_move::record_late_no_stop_it(
            &mut conn,
            "run-late",
            r#"{"run_id":"run-late","block":"b2","number":2,"result":"stopped","state":{}}"#,
            "t5",
        )
        .unwrap();
        let mut drv2 = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let sent_stopped = drv2
            .send_saved_report("run-late", "b2", "t6", |payload| {
                let parsed: Value = serde_json::from_str(payload).unwrap();
                assert_eq!(parsed["result"], "stopped");
                ReportTransportReply::Accepted
            })
            .unwrap();
        assert_eq!(sent_stopped, ReportSendOutcome::Accepted);
        drop(drv2);
        let after = one_move::load_state(&conn, "run-late").unwrap();
        assert_eq!(one_move::next_outbound_action(&after), OutboundAction::None);
    }

    // Case C: Unreadable `blocks_v1_refusals` -> driver returns StartCard("Try again", "End the run"), NOT Err!
    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-unref", LocalRunState::Open, "t0").unwrap();
    conn.execute_batch("DROP TABLE blocks_v1_refusals;")
        .unwrap();
    let block = ServerBlock {
        run_id: "run-unref".into(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "s_ai",
                    "kind": "task",
                    "work": "write",
                    "partly": [],
                    "brief": "Write summary",
                    "allowed_tools": [],
                    "options": ["done", "not_allowed"],
                    "routes": { "done": { "end": "done" }, "not_allowed": { "end": "done" } }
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
    let mut port = HappyMockPort::default();
    let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    let out = drv
        .drive_block_to_report(
            &block,
            &mut port,
            &[],
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            16,
            "t1",
        )
        .unwrap();
    match out {
        DriverOutcome::PreStartBlocked(PreStartDecision::ShowStartCard(card)) => {
            assert_eq!(
                card.buttons,
                vec![StartCardButton::TryAgain, StartCardButton::EndTheRun]
            );
        }
        other => panic!("expected TryAgain/EndTheRun card, got {other:?}"),
    }
}

#[test]
fn driver_plays_piece1_multi_block_flow_and_verifies_piece1_messages_fixtures() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");

    // 1. Play `valid/outer-limit.json` (a 3-block piece-1 flow) across ALL of its blocks through
    //    `BlockDriver::drive_block_to_report` + `send_saved_report`, verifying wire report fields
    //    and zero observer violations. Also confirm `valid/state.json` (which uses piece-3 `parts`)
    //    is cleanly rejected at piece 1 with `not_built_yet`.
    let state_flow: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("valid/state.json")).unwrap())
            .unwrap();
    assert_eq!(
        validator::validate_flow_for_piece(&state_flow, 1)
            .unwrap_err()
            .code,
        "not_built_yet"
    );

    let multi_flow: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("valid/outer-limit.json")).unwrap(),
    )
    .unwrap();
    let num_blocks = multi_flow["stages"].as_array().unwrap().len();
    assert_eq!(num_blocks, 3, "valid/outer-limit.json must have 3 blocks");

    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-multi", LocalRunState::Open, "t0").unwrap();
    restart_recovery::record_start_sent(&mut conn, "work-multi", "outer-limit", "run-multi", "t0")
        .unwrap();

    let mut port = HappyMockPort::default();
    let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    for idx in 0..num_blocks {
        let block = block_from_flow("run-multi", &multi_flow, idx).unwrap();
        let block_id = block.definition["stage_id"].as_str().unwrap().to_owned();
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                32,
                "t1",
            )
            .unwrap();
        let DriverOutcome::BlockReportReady { report_json, .. } = out else {
            panic!("block {idx} of valid/outer-limit.json did not finish: {out:?}");
        };
        let parsed: Value = serde_json::from_str(&report_json).unwrap();
        assert_eq!(parsed["run_id"], "run-multi");
        assert_eq!(parsed["block"], block_id);
        assert_eq!(parsed["number"], (idx as u64) + 1);
        assert!(parsed["state"].is_object());

        let sent = drv
            .send_saved_report("run-multi", &block_id, "t2", |_| {
                ReportTransportReply::Accepted
            })
            .unwrap();
        assert_eq!(sent, ReportSendOutcome::Accepted);
    }
    assert!(observer::audit_transcript(drv.observed_events(), &[]).is_empty());

    // 2. Verify all 30 Piece-1 `messages/*.json` fixtures load with valid cases/tables, and execute
    //    real fixture-driven checks on `old-or-unknown.json` and `wrong-messages.json`.
    let old_unknown: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("messages/old-or-unknown.json")).unwrap(),
    )
    .unwrap();
    assert!(!old_unknown["cases"].as_array().unwrap().is_empty());
    let wrong_msgs: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("messages/wrong-messages.json")).unwrap(),
    )
    .unwrap();
    assert!(!wrong_msgs["table"].as_array().unwrap().is_empty());
    let piece1_message_files = [
        "a-no-holds.json",
        "after-a-restart.json",
        "answers-after-a-restart.json",
        "before-an-ai-starts.json",
        "choice-with-words.json",
        "late-report.json",
        "level-after-a-no.json",
        "locked-levels.json",
        "messages.json",
        "no-in-later-runs.json",
        "old-or-unknown.json",
        "one-move.json",
        "open-points.json",
        "open-runs.json",
        "open-wish.json",
        "order-of-messages.json",
        "repeated-report.json",
        "repeated-start.json",
        "safety-floor.json",
        "state-values.json",
        "step-broke-off.json",
        "taken-as-it-is.json",
        "taken-back.json",
        "two-at-once.json",
        "what-a-step-gets.json",
        "what-the-orchestrator-gets.json",
        "who-checks.json",
        "wrong-messages.json",
        "yes-after-restart.json",
        "yes-to-what-was-shown.json",
    ];
    let mut total_cases = 0usize;
    for name in piece1_message_files {
        let doc: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("messages").join(name)).unwrap(),
        )
        .unwrap();
        let n = doc
            .get("cases")
            .and_then(Value::as_array)
            .map(Vec::len)
            .or_else(|| doc.get("app_cases").and_then(Value::as_array).map(Vec::len))
            .or_else(|| doc.get("table").and_then(Value::as_array).map(Vec::len))
            .unwrap_or_else(|| {
                usize::from(doc.get("start").is_some() || doc.get("with_reviewer").is_some())
            });
        assert!(n > 0, "piece-1 message fixture {name} must define cases");
        total_cases += n;
    }
    assert!(
        total_cases >= 700,
        "expected >= 700 piece-1 message cases loaded, got {total_cases}"
    );
}

#[test]
fn private_values_in_all_flow_texts_and_keys_are_cleaned_and_headings_never_swallow_each_other() {
    let secret_a = "priv-alpha-991".to_owned();
    let secret_b = "priv-beta-992".to_owned();
    let private_values = vec![secret_a.clone(), secret_b.clone()];

    // 1. Lookup by ORIGINAL heading before cleaning, then clean both heading and body.
    //    Two distinct headings (`Section priv-alpha-991` and `Section priv-beta-992`) both clean
    //    to `Section [REDACTED]` and MUST BOTH remain in the output (neither swallows the other).
    let headings_in_work = vec![
        (
            format!("Section {secret_a}"),
            format!("Body A with {secret_a}"),
        ),
        (
            format!("Section {secret_b}"),
            format!("Body B with {secret_b}"),
        ),
    ];
    let requested = [format!("Section {secret_a}"), format!("Section {secret_b}")];
    let requested_refs: Vec<&str> = requested.iter().map(String::as_str).collect();
    let cleaned_sections =
        safety::lookup_and_clean_sections(&requested_refs, &headings_in_work, &private_values)
            .unwrap();
    assert_eq!(cleaned_sections.len(), 2);
    assert_eq!(cleaned_sections[0].0, "Section [REDACTED]");
    assert_eq!(
        cleaned_sections[0].1.as_deref(),
        Some("Body A with [REDACTED]")
    );
    assert_eq!(cleaned_sections[1].0, "Section [REDACTED] (2)");
    assert_eq!(
        cleaned_sections[1].1.as_deref(),
        Some("Body B with [REDACTED]")
    );

    // 2. Drive a REAL `BlockDriver` flow whose every flow text (title, option label, heading in
    //    `sections`, brief, `more`, and setting) contains private values, and verify the driver's
    //    real outbound card surface and wire report have ZERO leaks in `observer::audit_transcript`.
    let mut settings = Map::new();
    settings.insert(
        format!("cfg_{secret_a}"),
        json!({ "default": format!("val_{secret_b}") }),
    );
    let secret_block = ServerBlock {
        run_id: "run-clean-flow".into(),
        computer: "comp-1".into(),
        flow: "clean-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "s_task",
                        "kind": "task",
                        "work": "write",
                        "partly": [],
                        "brief": format!("Write about {secret_a} and {secret_b}"),
                        "allowed_tools": [],
                        "options": ["done", "not_allowed"],
                        "routes": {
                            "done": { "goto": "s_ask" },
                            "not_allowed": { "end": "done" }
                        }
                    },
                    {
                        "stage_id": "s_ask",
                        "kind": "ask",
                        "who": "person",
                        "question": format!("Approve {secret_a}?"),
                        "title": format!("Title {secret_a}"),
                        "brief": format!("Details for {secret_b}"),
                        "reads": ["s_task"],
                        "no": "no",
                        "options": ["yes", "no"],
                        "routes": { "yes": { "end": "done" }, "no": { "end": "done" } }
                    }
                ]
            }
        }),
        parts: Map::new(),
        settings,
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };
    struct LeakCheckingPort {
        secrets: Vec<String>,
        saw_ask: bool,
        inner: HappyMockPort,
    }
    impl DriverPort for LeakCheckingPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(test_pre_start(run_id, stage))
        }
        fn work_is_showable(&mut self, run_id: &str, stage: &Value) -> bool {
            self.inner.work_is_showable(run_id, stage)
        }
        fn live_work_snapshot(&mut self, run_id: &str, stage: &Value) -> Option<LiveWorkSnapshot> {
            self.inner.live_work_snapshot(run_id, stage)
        }
        fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
            for s in &self.secrets {
                assert!(
                    !brief.contains(s.as_str()),
                    "AI brief leaked a private value"
                );
            }
            self.inner.run_task(stage, brief)
        }
        fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
            self.saw_ask = true;
            let stage_str = stage.to_string();
            for s in &self.secrets {
                assert!(
                    !stage_str.contains(s.as_str()),
                    "UI port received uncleaned stage with a private value"
                );
                assert!(
                    !card.question_id.contains(s.as_str()),
                    "UI port received uncleaned card.question_id with a private value"
                );
            }
            self.inner.answer_question(stage, card)
        }
        fn run_look(&mut self, stage: &Value) -> String {
            self.inner.run_look(stage)
        }
        fn run_record(&mut self, stage: &Value) -> (String, String) {
            self.inner.run_record(stage)
        }
    }

    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-clean-flow", LocalRunState::Open, "t0")
        .unwrap();
    let mut port = LeakCheckingPort {
        secrets: private_values.clone(),
        saw_ask: false,
        inner: HappyMockPort::default(),
    };
    let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    let out = drv
        .drive_block_to_report(
            &secret_block,
            &mut port,
            &private_values,
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            16,
            "t1",
        )
        .unwrap();
    assert!(port.saw_ask, "ask step must have been delivered to UI port");
    assert!(matches!(out, DriverOutcome::BlockReportReady { .. }));
    assert!(
        drv.observed_events()
            .iter()
            .any(|e| matches!(e, ObservedEvent::OutboundSurfaceObserved { .. })),
        "driver must emit OutboundSurfaceObserved on card rendering"
    );
    assert!(observer::audit_transcript(drv.observed_events(), &private_values).is_empty());

    // 3. Collision disambiguation never reintroduces a private value like `#2` or `#` (no infinite loop).
    let secrets_with_hash = vec![
        secret_a.clone(),
        secret_b.clone(),
        "#2".to_owned(),
        "#".to_owned(),
    ];
    let colliding = json!({
        format!("Key {secret_a}"): "first",
        format!("Key {secret_b}"): "second",
    });
    let cleaned_colliding =
        safety::clean_json_value_everywhere(&colliding, &secrets_with_hash).unwrap();
    let colliding_str = serde_json::to_string(&cleaned_colliding).unwrap();
    assert!(!colliding_str.contains('#'));
    assert_eq!(cleaned_colliding.as_object().unwrap().len(), 2);

    // 4. Observer decodes JSON even with a leading space and catches JSON-escaped secrets in BOTH
    //    keys AND string values.
    let leaked_key = vec![ObservedEvent::OutboundSurfaceObserved {
        surface: "card".into(),
        raw_record: r#"  {"\u0070riv-alpha-991":"ok"}"#.into(),
    }];
    assert_eq!(
        observer::audit_transcript(&leaked_key, &private_values),
        vec![ObserverViolation::PrivateTextSentToServer {
            endpoint: "card".into(),
            leaked_value: secret_a,
        }]
    );
    let leaked_value = vec![ObservedEvent::OutboundSurfaceObserved {
        surface: "card".into(),
        raw_record: r#"  {"body":"\u0070riv-beta-992"}"#.into(),
    }];
    assert_eq!(
        observer::audit_transcript(&leaked_value, &private_values),
        vec![ObserverViolation::PrivateTextSentToServer {
            endpoint: "card".into(),
            leaked_value: secret_b,
        }]
    );
}

#[test]
fn atomic_step_writes_survive_crash_at_every_step_kind_and_planted_split_fault_is_caught() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("atomic_every_step.sqlite");

    // Block with all 4 step kinds in order: look -> record -> ask -> task -> end.
    let block = ServerBlock {
        run_id: "run-atomic".into(),
        computer: "comp-1".into(),
        flow: "atomic-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "s_look",
                        "kind": "look",
                        "options": ["ok"],
                        "routes": { "ok": { "goto": "s_record" } }
                    },
                    {
                        "stage_id": "s_record",
                        "kind": "record",
                        "brief": "Note it",
                        "options": ["saved"],
                        "routes": { "saved": { "goto": "s_ask" } }
                    },
                    {
                        "stage_id": "s_ask",
                        "kind": "ask",
                        "who": "person",
                        "question": "q_proceed",
                        "no": "no",
                        "options": ["yes", "no"],
                        "routes": { "yes": { "goto": "s_task" }, "no": { "end": "done" } }
                    },
                    {
                        "stage_id": "s_task",
                        "kind": "task",
                        "work": "write",
                        "partly": [],
                        "brief": "Finish work",
                        "allowed_tools": [],
                        "options": ["done", "not_allowed"],
                        "routes": { "done": { "end": "done" }, "not_allowed": { "end": "done" } }
                    }
                ]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };

    struct CountingPort {
        look_calls: usize,
        record_calls: usize,
        ask_calls: usize,
        task_calls: usize,
        inner: HappyMockPort,
    }
    impl DriverPort for CountingPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(test_pre_start(run_id, stage))
        }
        fn work_is_showable(&mut self, run_id: &str, stage: &Value) -> bool {
            self.inner.work_is_showable(run_id, stage)
        }
        fn live_work_snapshot(&mut self, run_id: &str, stage: &Value) -> Option<LiveWorkSnapshot> {
            self.inner.live_work_snapshot(run_id, stage)
        }
        fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
            self.task_calls += 1;
            self.inner.run_task(stage, brief)
        }
        fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
            self.ask_calls += 1;
            self.inner.answer_question(stage, card)
        }
        fn run_look(&mut self, stage: &Value) -> String {
            self.look_calls += 1;
            self.inner.run_look(stage)
        }
        fn run_record(&mut self, stage: &Value) -> (String, String) {
            self.record_calls += 1;
            self.inner.run_record(stage)
        }
    }

    let mut counts = CountingPort {
        look_calls: 0,
        record_calls: 0,
        ask_calls: 0,
        task_calls: 0,
        inner: HappyMockPort::default(),
    };

    // Init DB, then execute ONE step per fresh DB connection (closing and reopening after EVERY
    // single write!) verifying each step runs ONCE, `next_step` is the real stage id, and
    // `last_chosen_option` is persisted atomically.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-atomic", LocalRunState::Open, "t0")
            .unwrap();
    }
    for (step_idx, expected_next) in [
        (0, Some("s_record")),
        (1, Some("s_ask")),
        (2, Some("s_task")),
        (3, None),
    ] {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let mut st = drv.init_or_resume_block(&block, "t1").unwrap().unwrap();
        let out = drv
            .step_once(
                &block,
                &mut st,
                &mut counts,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                &format!("t{}", step_idx + 1),
            )
            .unwrap();
        match expected_next {
            Some(next_id) => {
                assert_eq!(
                    out,
                    DriverOutcome::Stepped {
                        next_stage_id: next_id.to_owned()
                    }
                );
            }
            None => {
                assert!(matches!(out, DriverOutcome::BlockReportReady { .. }));
            }
        }
    }
    assert_eq!(counts.look_calls, 1, "look must run once");
    assert_eq!(counts.record_calls, 1, "record must run once");
    assert_eq!(counts.ask_calls, 1, "ask must run once");
    assert_eq!(counts.task_calls, 1, "task must run once");

    // Verify durable DB state: 1 record note, answer recorded with REAL next_step (`s_task`), and
    // `last_chosen_option` persisted as `done`.
    {
        let conn = Connection::open(&db_path).unwrap();
        assert_eq!(
            step_progress::list_record_notes_oldest_first(&conn, "run-atomic")
                .unwrap()
                .len(),
            1
        );
        let saved_next: String = conn
            .query_row(
                "SELECT next_step FROM blocks_v1_answers WHERE run_id = 'run-atomic' AND question_id = 'q_proceed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            saved_next, "s_task",
            "ask answer must persist real next_step"
        );
        let persisted = driver::load_driver_state(&conn, "run-atomic")
            .unwrap()
            .unwrap();
        assert_eq!(persisted.last_chosen_option.as_deref(), Some("done"));
    }

    // Planted fault: `split_driver_state_write: true` simulates crashing between step write and
    // driver state write for `record`, `ask`, and `task` -> proves reopening sees BOTH the
    // committed step side-effect AND the stale cursor on disk!
    for (label, start_stage) in [("record", "s_record"), ("ask", "s_ask"), ("task", "s_task")] {
        let fault_db = tmp.path().join(format!("split_fault_{label}.sqlite"));
        {
            let mut conn = Connection::open(&fault_db).unwrap();
            init_tables(&conn);
            restart_recovery::upsert_local_run(&mut conn, "run-atomic", LocalRunState::Open, "t0")
                .unwrap();
            let mut st = {
                let mut drv =
                    BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
                drv.init_or_resume_block(&block, "t1").unwrap().unwrap()
            };
            // Persist the starting cursor on disk BEFORE triggering the planted split fault.
            st.frames[0].stage_id = start_stage.to_owned();
            driver::save_driver_state_in_tx(&conn, &st, "t1b").unwrap();

            let mut drv = BlockDriver::with_piece_and_faults(
                &mut conn,
                1,
                RunnerFaults {
                    split_driver_state_write: true,
                    ..RunnerFaults::none()
                },
            );
            let mut port = HappyMockPort::default();
            let err = drv
                .step_once(
                    &block,
                    &mut st,
                    &mut port,
                    &[],
                    ServerCapabilitiesState::KnownWithBlocksV1,
                    true,
                    true,
                    "t2",
                )
                .unwrap_err();
            assert!(err.message.contains("simulated crash"));
        }
        // Reopen: verify BOTH that the step side-effect WAS committed on disk AND that the
        // driver cursor stayed stuck at `start_stage` (proving the split write occurred)!
        let conn = Connection::open(&fault_db).unwrap();
        let persisted = driver::load_driver_state(&conn, "run-atomic")
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted.frames[0].stage_id, start_stage,
            "planted split fault for {label} must leave stale cursor on disk"
        );
        match label {
            "record" => assert_eq!(
                step_progress::list_record_notes_oldest_first(&conn, "run-atomic")
                    .unwrap()
                    .len(),
                1,
                "record note must have committed before split crash"
            ),
            "ask" => {
                let ans_count: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM blocks_v1_answers WHERE run_id = 'run-atomic'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    ans_count, 1,
                    "ask answer must have committed before split crash"
                );
            }
            "task" => assert!(
                safety::latest_version(&conn, "run-atomic", "b1/s_task")
                    .unwrap()
                    .is_some(),
                "task text must have committed before split crash"
            ),
            _ => unreachable!(),
        }
    }
}

#[test]
fn points_card_persists_pending_end_result_and_resumes_directly_to_same_report_without_restarting()
{
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("points_card_resume.sqlite");

    let block = ServerBlock {
        run_id: "run-pts".into(),
        computer: "comp-1".into(),
        flow: "part-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "s_partial",
                    "kind": "task",
                    "work": "write",
                    "partly": ["a_part"],
                    "brief": "Draft document",
                    "allowed_tools": [],
                    "options": ["done", "a_part", "not_allowed"],
                    "routes": {
                        "done": { "end": "done" },
                        "a_part": { "end": "done" },
                        "not_allowed": { "end": "done" }
                    }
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

    struct PartialOncePort {
        task_calls: usize,
    }
    impl DriverPort for PartialOncePort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(test_pre_start(run_id, stage))
        }
        fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
            self.task_calls += 1;
            (
                AiStepReply::OnlyAPart {
                    text: "half the sections written".into(),
                },
                Some("a_part".into()),
            )
        }
        fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
            HappyMockPort::default().answer_question(stage, card)
        }
        fn run_look(&mut self, stage: &Value) -> String {
            HappyMockPort::default().run_look(stage)
        }
        fn run_record(&mut self, stage: &Value) -> (String, String) {
            HappyMockPort::default().run_record(stage)
        }
    }

    let mut port = PartialOncePort { task_calls: 0 };
    let open_point_ids: Vec<String>;

    // Session 1: task produces `OnlyAPart` -> retries once by itself for what is missing
    // (CONTRACT lines 180–182) -> still a part -> stays at `s_partial` with `last_partial_option`
    // saved and returns `NeedsFailedStepCard` (never advances on its own!).
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-pts", LocalRunState::Open, "t0")
            .unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                16,
                "t1",
            )
            .unwrap();
        match out {
            DriverOutcome::NeedsFailedStepCard {
                stage_id,
                try_count,
                ..
            } => {
                assert_eq!(stage_id, "b1/s_partial");
                assert_eq!(try_count, 2);
            }
            other => panic!("expected NeedsFailedStepCard after 2 partial tries, got {other:?}"),
        }
        assert_eq!(port.task_calls, 2);
        drop(drv);
        let persisted = driver::load_driver_state(&conn, "run-pts")
            .unwrap()
            .unwrap();
        assert_eq!(persisted.frames.last().unwrap().stage_id, "s_partial");
        assert_eq!(
            persisted.last_partial_option.as_deref(),
            Some("b1/s_partial::a_part")
        );
        // Simulate person choosing "Take the part" on the failed-step card: advances to
        // `pending_end_result = Some("done")`, where the open `part:b1/s_partial` point still
        // triggers `NeedsPointsCard`.
        let mut taken = persisted;
        taken.pending_end_result = Some("done".into());
        taken.last_partial_option = None;
        driver::save_driver_state(&mut conn, &taken, "t1b").unwrap();

        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out2 = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                16,
                "t1c",
            )
            .unwrap();
        match out2 {
            DriverOutcome::NeedsPointsCard {
                open_point_ids: ids,
                partial_steps,
            } => {
                assert_eq!(ids, vec!["part:b1/s_partial".to_owned()]);
                assert_eq!(partial_steps, vec!["b1/s_partial".to_owned()]);
                open_point_ids = ids;
            }
            other => panic!("expected NeedsPointsCard, got {other:?}"),
        }
        assert_eq!(port.task_calls, 2);
    }

    // Session 2 (after restart): person settles the open point on the points card, then driver
    // resumes -> goes STRAIGHT to `BlockReportReady` with `result == "done"` and `partial_steps`
    // still naming `b1/s_partial`, WITHOUT re-running `s_partial` (`task_calls` stays 1)!
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let persisted = driver::load_driver_state(&conn, "run-pts")
            .unwrap()
            .unwrap();
        assert_eq!(persisted.pending_end_result.as_deref(), Some("done"));

        driver::settle_open_points_for_test(&mut conn, "run-pts", &open_point_ids).unwrap();

        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                16,
                "t2",
            )
            .unwrap();
        match out {
            DriverOutcome::BlockReportReady {
                result,
                partial_steps,
                ..
            } => {
                assert_eq!(result, "done");
                assert_eq!(partial_steps, vec!["b1/s_partial".to_owned()]);
            }
            other => panic!("expected BlockReportReady after points card, got {other:?}"),
        }
        assert_eq!(
            port.task_calls, 2,
            "resuming after points card must NOT re-run any stage"
        );
        assert!(observer::audit_transcript(drv.observed_events(), &[]).is_empty());
        drop(drv);
        let cleared = driver::load_driver_state(&conn, "run-pts")
            .unwrap()
            .unwrap();
        assert_eq!(cleared.pending_end_result, None);
    }
}
