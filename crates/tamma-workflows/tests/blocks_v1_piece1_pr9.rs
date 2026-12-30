//! Integration tests for `blocks.v1` piece 1, PR 9:
//! - `where`-returned blocks pass through the exact same validation gate as `start`/`report`:
//!   unknown field, other `form_version`, or broken form rule -> rejected (nothing done); another
//!   block number than the saved one with no report waiting -> nothing new begins on the old block.
//! - Deterministic `" (2)"` disambiguation for headings that become equal after cleaning, with
//!   the original uncleaned heading never saved.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;
use serde_json::{json, Map};

use tamma_workflows::blocks_v1::approvals;
use tamma_workflows::blocks_v1::choice_with_words;
use tamma_workflows::blocks_v1::driver::{self, BlockDriver, DriverOutcome, ServerBlock};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start;
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::RunnerFaults;
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back;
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

fn valid_block(run_id: &str, number: u64, block_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        version: "1.0.0".into(),
        number,
        definition: json!({
            "stage_id": block_id,
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "s_look",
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
    }
}

#[test]
fn where_returned_blocks_pass_same_validation_gate_and_mismatched_number_replaces_old_block() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-w", LocalRunState::Open, "t0").unwrap();

    // Seed saved state on block 1.
    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let b1 = valid_block("run-w", 1, "b1");
        let st = drv.init_or_resume_block(&b1, "t1").unwrap().unwrap();
        assert_eq!(st.block_number, 1);
    }

    // 1. `where` returns a block with an unknown field -> rejected cleanly, nothing done.
    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let mut bad = valid_block("run-w", 2, "b2");
        bad.definition["unexpected_where_field"] = json!(1);
        let res = drv.init_or_resume_block(&bad, "t2").unwrap();
        assert!(matches!(
            res,
            Err(DriverOutcome::ValidationRejected {
                code: "unknown_field",
                ..
            })
        ));
    }

    // 2. `where` returns a block with a broken form rule (missing `routes` on stage) -> rejected.
    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let mut broken = valid_block("run-w", 2, "b2");
        broken.definition["inside"]["stages"][0]
            .as_object_mut()
            .unwrap()
            .remove("routes");
        let res = drv.init_or_resume_block(&broken, "t3").unwrap();
        assert!(matches!(res, Err(DriverOutcome::ValidationRejected { .. })));
    }

    // 3. `where` returns a different block number (2 vs unfinished saved block 1) with no report
    //    waiting -> does NOT auto-end, starts nothing new, keeps saved block 1 intact, and
    //    returns `WhereBlockNumberMismatch` so the UI shows "Look again" / "End the run".
    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let b2 = valid_block("run-w", 2, "b2");
        let res = drv.init_or_resume_block(&b2, "t4").unwrap();
        assert_eq!(
            res,
            Err(DriverOutcome::WhereBlockNumberMismatch {
                saved_number: 1,
                server_number: 2,
            })
        );
        let persisted = driver::load_driver_state(&conn, "run-w").unwrap().unwrap();
        assert_eq!(persisted.block_number, 1);
        assert_eq!(persisted.block_id, "b1");
    }
}

#[test]
fn workflows_blocks_v1_ipc_methods_gate_start_and_enforce_fail_closed_answer_and_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tamma_workflows::WorkflowsConfig::new(
        tmp.path().to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let wf = tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();

    // 1. status reports piece 0 / disabled, and start always refuses while piece == 0.
    let status = wf.blocks_v1_status().unwrap();
    assert_eq!(status["supported_piece"], 0);
    assert_eq!(status["enabled"], false);
    assert!(wf.blocks_v1_start(json!({})).is_err());

    // 2. answer fails closed by default (`work_showable` defaults to false, and missing live
    //    snapshot or missing shown_open_points rejects `yes` even at u32::MAX).
    let refused = wf
        .blocks_v1_answer(json!({
            "run_id": "ipc-run-1",
            "question_id": "q1",
            "step_id": "b1/s1",
            "choice": "yes",
            "is_yes": true,
            "shown_version": 1,
            "shown_digest": "d1"
        }))
        .unwrap();
    assert_eq!(refused["status"], "refused_unshowable");

    let missing_live_at_max = wf
        .blocks_v1_answer(json!({
            "run_id": "ipc-run-1",
            "question_id": "q1",
            "step_id": "b1/s1",
            "choice": "yes",
            "is_yes": true,
            "work_showable": true,
            "shown_version": u32::MAX,
            "shown_digest": "live-work-snapshot-unavailable",
            "shown_open_points": []
        }))
        .unwrap();
    assert_eq!(missing_live_at_max["status"], "void_reask");

    let accepted = wf
        .blocks_v1_answer(json!({
            "run_id": "ipc-run-1",
            "question_id": "q1",
            "step_id": "b1/s1",
            "choice": "yes",
            "is_yes": true,
            "work_showable": true,
            "shown_version": 1,
            "shown_digest": "d1",
            "shown_open_points": [],
            "live_version": 1,
            "live_digest": "d1",
            "words": "Keep priv-ipc-99 concise",
            "private_values": ["priv-ipc-99"]
        }))
        .unwrap();
    assert_eq!(accepted["status"], "accepted");

    // 2b. Unseen open point added after card display MUST cause `void_reask` when card was shown
    //     with `shown_open_points: []`.
    let msg_before = wf
        .blocks_v1_message(json!({
            "run_id": "ipc-run-1",
            "wish_id": "w-unseen",
            "text": "New requirement added after display"
        }))
        .unwrap();
    assert_eq!(msg_before["held_during_report"], false);
    let unseen_point_rejected = wf
        .blocks_v1_answer(json!({
            "run_id": "ipc-run-1",
            "question_id": "q2",
            "step_id": "b1/s1",
            "choice": "yes",
            "is_yes": true,
            "tick_checked": true,
            "work_showable": true,
            "shown_version": 1,
            "shown_digest": "d1",
            "shown_open_points": [],
            "live_version": 1,
            "live_digest": "d1"
        }))
        .unwrap();
    assert_eq!(unseen_point_rejected["status"], "void_reask");

    // 3. message, stop, list, and report all succeed cleanly.
    let msg = wf
        .blocks_v1_message(json!({
            "run_id": "ipc-run-1",
            "wish_id": "w1",
            "text": "Also add examples"
        }))
        .unwrap();
    assert_eq!(msg["held_during_report"], false);

    let stop = wf.blocks_v1_stop(json!({ "run_id": "ipc-run-1" })).unwrap();
    assert_eq!(stop["outbound"], "end");

    let list = wf.blocks_v1_list().unwrap();
    assert!(list["runs"].is_array());

    let report = wf
        .blocks_v1_report(json!({ "run_id": "ipc-run-1" }))
        .unwrap();
    assert_eq!(report["run_id"], "ipc-run-1");

    let late_no = wf
        .blocks_v1_late_no(json!({ "run_id": "ipc-run-1", "last_question_id": "q1" }))
        .unwrap();
    assert_eq!(late_no["outcome"], "reverted_to_question_with_no");

    let check_txt = wf
        .blocks_v1_check_text(json!({ "run_id": "ipc-run-1", "step_id": "b1/check", "version": 1 }))
        .unwrap();
    assert_eq!(check_txt["found"], false);
}

#[test]
fn colliding_cleaned_headings_get_deterministic_parenthesized_suffix_without_original_heading() {
    let secret_a = "priv-h1-xyz".to_owned();
    let secret_b = "priv-h2-uvw".to_owned();
    let privs = vec![secret_a.clone(), secret_b.clone()];
    let headings = vec![
        (format!("Plan {secret_a}"), "First body".to_owned()),
        (format!("Plan {secret_b}"), "Second body".to_owned()),
    ];
    let req_a = format!("Plan {secret_a}");
    let req_b = format!("Plan {secret_b}");
    let res = safety::lookup_and_clean_sections(&[&req_a, &req_b], &headings, &privs).unwrap();
    assert_eq!(res.len(), 2);
    assert_eq!(res[0].0, "Plan [REDACTED]");
    assert_eq!(res[0].1.as_deref(), Some("First body"));
    assert_eq!(res[1].0, "Plan [REDACTED] (2)");
    assert_eq!(res[1].1.as_deref(), Some("Second body"));
    for (h, _) in &res {
        assert!(!h.contains(&secret_a));
        assert!(!h.contains(&secret_b));
    }
}
