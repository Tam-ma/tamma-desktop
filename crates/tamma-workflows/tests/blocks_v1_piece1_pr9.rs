//! Integration tests for `blocks.v1` piece 1, PR 9 / 9b:
//! - `where`-returned blocks pass through the same validation gate; unfinished local blocks reject
//!   mismatched server block numbers (including when a report is waiting and the server returns
//!   anything other than `saved + 1`).
//! - Daemon-owned open cards (`blocks_v1_open_cards`): window sends ONLY `{ card_id, button_id,
//!   tick_checked, words }`; daemon reads live work, live open points, private values, button
//!   meaning, and open-run status itself.
//! - Outside file change, unseen open point, stopped run, unknown card, unknown button, second
//!   click (`already_answered`), late-No after a non-yes choice with words (reverting answer,
//!   recording refusal, reopening settled points, restoring driver state across restart), and
//!   late-No when a report may be out (daemon opens `late_no` card and builds `stopped` report).
//! - Exhaustive `(card_kind, button_id) -> AppCardAction` table check across every app card.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{json, Map};

use tamma_workflows::blocks_v1::approvals;
use tamma_workflows::blocks_v1::choice_with_words;
use tamma_workflows::blocks_v1::driver::{self, BlockDriver, DriverOutcome, ServerBlock};
use tamma_workflows::blocks_v1::one_move::{self, OutboundAction};
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint};
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start;
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::RunnerFaults;
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::service_ipc::{
    self, resolve_app_card_action, OpenCardSpec, SavedCardButton,
};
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
    service_ipc::ensure_tables(conn).unwrap();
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
fn where_returned_blocks_pass_same_validation_gate_and_mismatched_number_is_rejected() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-w", LocalRunState::Open, "t0").unwrap();

    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let b1 = valid_block("run-w", 1, "b1");
        let st = drv.init_or_resume_block(&b1, "t1").unwrap().unwrap();
        assert_eq!(st.block_number, 1);
    }

    // 1. Unknown field -> ValidationRejected.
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

    // 2. Missing `routes` on stage -> ValidationRejected.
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

    // 3. No report waiting: different block number (2 vs unfinished 1) -> WhereBlockNumberMismatch.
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
    }

    // 4. Report IS waiting: block 3 (not 1 + 1) -> STILL WhereBlockNumberMismatch; block 2 -> OK!
    one_move::save_pending_report(&mut conn, "run-w", r#"{"result":"done"}"#, "t5").unwrap();
    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let b3 = valid_block("run-w", 3, "b3");
        assert_eq!(
            drv.init_or_resume_block(&b3, "t6").unwrap(),
            Err(DriverOutcome::WhereBlockNumberMismatch {
                saved_number: 1,
                server_number: 3,
            })
        );
        let b2 = valid_block("run-w", 2, "b2");
        let st = drv.init_or_resume_block(&b2, "t7").unwrap().unwrap();
        assert_eq!(st.block_number, 2);
    }
}

#[test]
fn daemon_owned_cards_enforce_live_work_open_points_stop_single_answer_and_full_late_no() {
    let tmp = tempfile::tempdir().unwrap();
    let live_ver = Arc::new(AtomicU32::new(1));

    let open_wf = |dir: &std::path::Path, lv: Arc<AtomicU32>| {
        let cfg = tamma_workflows::WorkflowsConfig::new(
            dir.to_path_buf(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
        wf.set_blocks_v1_private_values(vec!["priv-daemon-secret-42".to_owned()]);
        wf.set_blocks_v1_live_work_reader(Arc::new(move |_run_id, _reads| {
            let v = lv.load(Ordering::SeqCst);
            Some((v, format!("digest-v{v}")))
        }));
        wf
    };

    let wf = open_wf(tmp.path(), Arc::clone(&live_ver));

    // 1. status is piece 0, start refuses, report on unknown run errors (never "open").
    assert_eq!(wf.blocks_v1_status().unwrap()["supported_piece"], 0);
    assert!(wf.blocks_v1_start(json!({})).is_err());
    assert!(wf
        .blocks_v1_report(json!({ "run_id": "nonexistent-run" }))
        .is_err());

    // 2. Untrusted caller fields (e.g. `is_yes`, `live_version`, `private_values`) are rejected
    //    by `deny_unknown_fields`, and unknown card id records nothing.
    assert!(wf
        .blocks_v1_answer(json!({
            "card_id": "c-1",
            "button_id": "yes",
            "is_yes": false
        }))
        .is_err());
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": "no-such-card", "button_id": "yes" }))
            .unwrap()["status"],
        "unknown_card"
    );

    // Seed a real open run + saved driver state + one open point.
    wf.with_conn_mut(|conn| {
        restart_recovery::upsert_local_run(conn, "run-9b", LocalRunState::Open, "t0")?;
        let mut drv = BlockDriver::with_piece_and_faults(conn, 1, RunnerFaults::none());
        let b1 = valid_block("run-9b", 1, "b1");
        let _ = drv.init_or_resume_block(&b1, "t0")?;
        open_points::save_step_work_and_points(
            conn,
            "run-9b",
            None,
            &[OpenPoint {
                run_id: "run-9b".into(),
                point_id: "pt-initial".into(),
                kind: approvals::OpenPointKind::Check,
                reason: "initial check warning".into(),
                subject_key: "b1/s_draft".into(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            }],
            false,
            "t0",
        )?;
        Ok(())
    })
    .unwrap();

    // 3. Daemon opens a real flow question card at live version 1.
    let card_id = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-q1".into(),
            run_id: "run-9b".into(),
            card_kind: "flow_question".into(),
            question_id: "q_review".into(),
            step_id: "b1/s_ask".into(),
            reads: vec!["b1/s_draft".into()],
            work_showable: true,
            buttons: vec![
                SavedCardButton {
                    id: "yes".into(),
                    is_yes: true,
                    is_no: false,
                    takes_words: "none".into(),
                    next_step: "s_done".into(),
                },
                SavedCardButton {
                    id: "revise".into(),
                    is_yes: false,
                    is_no: true,
                    takes_words: "must_be_filled".into(),
                    next_step: "s_draft".into(),
                },
            ],
        })
        .unwrap();

    // 3a. Unknown button rejected.
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": card_id, "button_id": "invented" }))
            .unwrap()["status"],
        "unknown_button"
    );

    // 3b. Outside file changes (live_ver 1 -> 2) AFTER card opened -> pressing `yes` returns
    //     `void_reask` (daemon reads live work itself, never trusting the window!).
    live_ver.store(2, Ordering::SeqCst);
    assert_eq!(
        wf.blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "yes",
            "tick_checked": true
        }))
        .unwrap()["status"],
        "void_reask"
    );

    // 3c. Restore live_ver to 1, but add an unseen open point after display -> STILL `void_reask`!
    live_ver.store(1, Ordering::SeqCst);
    wf.with_conn_mut(|conn| {
        open_points::save_step_work_and_points(
            conn,
            "run-9b",
            None,
            &[OpenPoint {
                run_id: "run-9b".into(),
                point_id: "pt-new".into(),
                kind: approvals::OpenPointKind::Wish,
                reason: "added after card opened".into(),
                subject_key: "w1".into(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            }],
            false,
            "t1",
        )
    })
    .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "yes",
            "tick_checked": true
        }))
        .unwrap()["status"],
        "void_reask"
    );

    // 4. Answer with a non-yes choice + words (containing a daemon-owned private value), then
    //    verify second click returns `already_answered`, then restart (reopen DB) and invoke
    //    `blocks_v1_late_no` -> deletes answer, records refusal, restores driver cursor, and
    //    reopens card!
    let ans_revise = wf
        .blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "revise",
            "words": "Fix priv-daemon-secret-42 please"
        }))
        .unwrap();
    assert_eq!(ans_revise["status"], "accepted");

    // Second click on same card MUST NOT overwrite the earlier answer.
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": card_id, "button_id": "yes" }))
            .unwrap()["status"],
        "already_answered"
    );

    // Verify outbound pending words were cleaned with daemon's own private_values!
    wf.read(|conn| {
        let words = choice_with_words::list_all_person_words_newest_first(conn, "run-9b")?;
        assert_eq!(words.len(), 1);
        assert!(!words[0].2.contains("priv-daemon-secret-42"));
        assert!(words[0].2.contains("[REDACTED]"));
        Ok(())
    })
    .unwrap();

    // Simulate restart by dropping `wf` and reopening from the same SQLite directory!
    drop(wf);
    let wf2 = open_wf(tmp.path(), Arc::clone(&live_ver));
    let late = wf2
        .blocks_v1_late_no(json!({ "run_id": "run-9b" }))
        .unwrap();
    assert_eq!(late["outcome"], "reverted_to_question_with_no");
    assert_eq!(late["reopened_card_id"], "card-q1");

    // Verify cursor restored to `s_look` (pre-answer state) and refusal recorded!
    wf2.read(|conn| {
        let drv_st = driver::load_driver_state(conn, "run-9b")?.unwrap();
        assert_eq!(drv_st.frames[0].stage_id, "s_look");
        let ans_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocks_v1_answers WHERE run_id = 'run-9b'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(ans_count, 0, "non-yes answer must be deleted by late_no");
        let ref_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocks_v1_refusals WHERE run_id = 'run-9b'",
            [],
            |r| r.get(0),
        )?;
        assert!(ref_count >= 1, "late_no must record durable refusal");
        Ok(())
    })
    .unwrap();

    // 5. Late-No when a report may already be out -> opens daemon-owned `late_no` card; clicking
    //    `stop_it` builds the `stopped` report inside the daemon (`SendStoppedReport`)!
    wf2.with_conn_mut(|conn| {
        one_move::save_pending_report(conn, "run-9b", r#"{"result":"done"}"#, "t5")?;
        let _ = one_move::mark_report_in_flight(conn, "run-9b", "b1", "t6")?;
        Ok(())
    })
    .unwrap();
    let held = wf2
        .blocks_v1_late_no(json!({ "run_id": "run-9b" }))
        .unwrap();
    assert_eq!(held["outcome"], "held_for_person_decision");
    assert_eq!(held["report_may_be_out"], true);
    let late_card_id = held["card_id"].as_str().unwrap().to_owned();
    let stop_it = wf2
        .blocks_v1_answer(json!({ "card_id": late_card_id, "button_id": "stop_it" }))
        .unwrap();
    assert_eq!(stop_it["status"], "action_applied");
    assert_eq!(stop_it["action"], "stop_it");
    wf2.read(|conn| {
        let st = one_move::load_state(conn, "run-9b")?;
        assert_eq!(
            one_move::next_outbound_action(&st),
            OutboundAction::SendStoppedReport
        );
        Ok(())
    })
    .unwrap();

    // 6. After stop, answering any open card returns `run_not_open`.
    assert_eq!(
        wf2.blocks_v1_answer(json!({ "card_id": "card-q1", "button_id": "yes" }))
            .unwrap()["status"],
        "run_not_open"
    );
}

#[test]
fn every_app_card_button_maps_to_an_explicit_daemon_action() {
    let table: &[(&str, &[&str])] = &[
        ("run_damaged", &["end_the_run"]),
        ("unreadable_store", &["try_again", "end_the_run"]),
        ("private_value_found", &["try_again", "end_the_run"]),
        ("old_ai_running", &["look_again", "end_the_run"]),
        ("where_block_mismatch", &["look_again", "end_the_run"]),
        (
            "waiting_for_provider",
            &["choose_another_ai", "wait", "end_the_run"],
        ),
        ("before_ai_start", &["choose_another_ai", "end_the_run"]),
        (
            "who_checks",
            &[
                "choose_another_ai",
                "same_model_fresh",
                "let_same_ai_check",
                "wait",
                "end_the_run",
            ],
        ),
        (
            "unreadable_message",
            &["try_again", "go_on_without_it", "end_the_run"],
        ),
        (
            "failed_step",
            &["try_again", "go_on_without_it", "end_the_run"],
        ),
        (
            "points_card",
            &["take_it_as_is", "work_on_it_again", "end_the_run"],
        ),
        ("late_no", &["stop_it", "let_it_finish"]),
        ("circle_limit", &["end_the_run"]),
    ];
    for (kind, buttons) in table {
        for btn in *buttons {
            assert!(
                resolve_app_card_action(kind, btn).is_some(),
                "app card `{kind}` button `{btn}` has no daemon action"
            );
        }
        assert!(
            resolve_app_card_action(kind, "bogus_button").is_none(),
            "unknown button on `{kind}` must be rejected"
        );
    }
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
