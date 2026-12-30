//! Integration tests for `blocks.v1` piece 1, PR 9 / 9b:
//! - `where`-returned blocks pass through the same validation gate; unfinished local blocks AND
//!   finished blocks with a waiting report reject mismatched server block numbers (only `saved + 1`
//!   is accepted when a report is waiting).
//! - Daemon-owned open cards (`blocks_v1_open_cards`): window sends ONLY `{ card_id, button_id,
//!   tick_checked, words }`; daemon hashes real on-disk files, checks live open points, enforces
//!   `offers_tick` / `takes_words` / single open card / `late_no_hold` / stopped run, commits
//!   atomically in one transaction, and runs full late-No reversal across restart.
//! - Exhaustive `(card_kind, button_id) -> AppCardAction` table check across every app card.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;
use serde_json::{json, Map, Value};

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
        assert!(matches!(
            drv.init_or_resume_block(&bad, "t2").unwrap(),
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
        assert!(matches!(
            drv.init_or_resume_block(&broken, "t3").unwrap(),
            Err(DriverOutcome::ValidationRejected { .. })
        ));
    }

    // 3. No report waiting: different block number -> WhereBlockNumberMismatch.
    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let b2 = valid_block("run-w", 2, "b2");
        assert_eq!(
            drv.init_or_resume_block(&b2, "t4").unwrap(),
            Err(DriverOutcome::WhereBlockNumberMismatch {
                saved_number: 1,
                server_number: 2,
            })
        );
    }

    // 4. Report IS waiting (even after frames were popped when the block report was prepared):
    //    block 3 (not 1 + 1) -> STILL WhereBlockNumberMismatch; block 2 -> OK!
    {
        let mut st = driver::load_driver_state(&conn, "run-w").unwrap().unwrap();
        st.frames.clear();
        st.pending_end_result = None;
        driver::save_driver_state_in_tx(&conn, &st, "t4b").unwrap();
    }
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

fn open_wf(dir: &std::path::Path) -> tamma_workflows::Workflows {
    let cfg = tamma_workflows::WorkflowsConfig::new(
        dir.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let wf = tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_blocks_v1_private_values(vec!["priv-daemon-secret-42".to_owned()]);
    wf
}

#[test]
fn daemon_owned_cards_enforce_real_disk_file_changes_open_points_single_answer_and_full_late_no() {
    let tmp = tempfile::tempdir().unwrap();
    let draft_file = tmp.path().join("draft.md");
    std::fs::write(&draft_file, "Version 1 on disk").unwrap();
    let db_path = tmp.path().join("workflows.sqlite");

    let wf = open_wf(tmp.path());

    // 1. status is piece 0, start refuses, report on unknown run errors (never "open").
    assert_eq!(wf.blocks_v1_status().unwrap()["supported_piece"], 0);
    assert!(wf.blocks_v1_start(json!({})).is_err());
    assert!(wf
        .blocks_v1_report(json!({ "run_id": "nonexistent-run" }))
        .is_err());

    // 2. Untrusted caller fields rejected by `deny_unknown_fields`, unknown card records nothing.
    assert!(wf
        .blocks_v1_answer(json!({ "card_id": "c-1", "button_id": "yes", "is_yes": false }))
        .is_err());
    assert!(wf
        .blocks_v1_message(json!({ "run_id": "r", "wish_id": "caller-id", "text": "hi" }))
        .is_err());
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": "no-such-card", "button_id": "yes" }))
            .unwrap()["status"],
        "unknown_card"
    );

    // Seed a real open run + saved driver state + one open point directly in `workflows.sqlite`.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "run-9b", LocalRunState::Open, "t0").unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let b1 = valid_block("run-9b", 1, "b1");
        let _ = drv.init_or_resume_block(&b1, "t0").unwrap();
        let _ = safety::save_cleaned_version(&conn, "run-9b", "b1/s_draft", "Draft v1", &[], "t0")
            .unwrap();
        open_points::save_step_work_and_points(
            &mut conn,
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
        )
        .unwrap();
    }

    // 3. Daemon opens a real flow question card tracking the REAL file on disk (`draft.md`).
    let card_id = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-q1".into(),
            run_id: "run-9b".into(),
            card_kind: "flow_question".into(),
            question_id: "q_review".into(),
            step_id: "b1/s_ask".into(),
            computer: "comp-9b".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec!["b1/s_draft".into()],
            tracked_files: vec![draft_file.to_string_lossy().into_owned()],
            work_showable: true,
            offers_tick: true,
            block_json: None,
            card_display_json: None,
            buttons: vec![
                SavedCardButton {
                    id: "yes".into(),
                    is_yes: true,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "s_done".into(),
                    app_word: "Yes".into(),
                    label: "Yes".into(),
                },
                SavedCardButton {
                    id: "revise_with_words".into(),
                    is_yes: false,
                    is_no: false,
                    is_handover: false,
                    takes_words: "must_be_filled".into(),
                    next_step: "s_draft".into(),
                    app_word: "Work on it again".into(),
                    label: "Work on it again".into(),
                },
            ],
        })
        .unwrap();

    // 3a. Unknown button rejected; words on `takes_words: "none"` rejected.
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": card_id, "button_id": "invented" }))
            .unwrap()["status"],
        "unknown_button"
    );
    assert_eq!(
        wf.blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "yes",
            "words": "not allowed here"
        }))
        .unwrap()["status"],
        "words_not_allowed"
    );

    // 3b. Mutate the REAL file `draft.md` on disk AFTER card opened -> pressing `yes` returns
    //     `void_reask` AND opens a fresh replacement card (`new_card_id`) in the same transaction!
    std::fs::write(&draft_file, "Modified from outside on disk!").unwrap();
    let reask1 = wf
        .blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "yes",
            "tick_checked": true
        }))
        .unwrap();
    assert_eq!(reask1["status"], "void_reask");
    let card_id_2 = reask1["new_card_id"].as_str().unwrap().to_owned();
    assert_ne!(card_id_2, card_id);

    // 3c. Add an unseen open point after `card_id_2` opened -> STILL `void_reask` with `card_id_3`!
    {
        let mut conn = Connection::open(&db_path).unwrap();
        open_points::save_step_work_and_points(
            &mut conn,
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
        .unwrap();
    }
    let reask2 = wf
        .blocks_v1_answer(json!({
            "card_id": card_id_2,
            "button_id": "yes",
            "tick_checked": true
        }))
        .unwrap();
    assert_eq!(reask2["status"], "void_reask");
    let card_id_3 = reask2["new_card_id"].as_str().unwrap().to_owned();

    // 4. Answer `card_id_3` with a non-yes onward choice + words (containing a daemon-owned
    //    private value), verify second click returns `already_answered`, restart (reopen DB), and
    //    invoke `blocks_v1_late_no` -> deletes answer + pending words, records refusal, converts
    //    withdrawn words into an info-only wish + OpenPointKind::Wish point, restores driver
    //    cursor, and reopens card!
    let ans_revise = wf
        .blocks_v1_answer(json!({
            "card_id": card_id_3,
            "button_id": "revise_with_words",
            "words": "Fix priv-daemon-secret-42 please"
        }))
        .unwrap();
    assert_eq!(ans_revise["status"], "accepted");

    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": card_id_3, "button_id": "yes" }))
            .unwrap()["status"],
        "already_answered"
    );

    // Outbound pending words were cleaned with daemon's own private_values!
    {
        let conn = Connection::open(&db_path).unwrap();
        let words = choice_with_words::list_all_person_words_newest_first(&conn, "run-9b").unwrap();
        assert_eq!(words.len(), 1);
        assert!(!words[0].2.contains("priv-daemon-secret-42"));
        assert!(words[0].2.contains("[REDACTED]"));
    }

    // Open a newer card before late-No reversal to prove reversal supersedes it so only 1 card is
    // active, and verify queued directive actions (`server_mismatch` -> `look_again`) are readable
    // and consumable through `blocks_v1_pending_card_actions` / `blocks_v1_consume_card_action`.
    let mismatch_card = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-mismatch-1".into(),
            run_id: "run-9b".into(),
            card_kind: "where_block_mismatch".into(),
            question_id: "where_block_mismatch".into(),
            step_id: "where_block_mismatch".into(),
            computer: "comp-9b".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    let queued = wf
        .blocks_v1_answer(json!({ "card_id": mismatch_card, "button_id": "look_again" }))
        .unwrap();
    assert_eq!(queued["status"], "action_queued");
    let pending_acts = wf.blocks_v1_pending_card_actions("run-9b").unwrap();
    assert_eq!(pending_acts.len(), 1);
    assert_eq!(pending_acts[0].action, "look_again");
    {
        // PR 9d Item 7: host-level actions like `look_again` stay unconsumed until the host loop
        // executes them and calls `blocks_v1_consume_card_action`.
        let mut conn = Connection::open(&db_path).unwrap();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let applied = drv.apply_pending_card_actions("run-9b", "t3").unwrap();
        assert!(applied.is_empty());
    }
    wf.blocks_v1_consume_card_action(&pending_acts[0].action_id)
        .unwrap();
    assert!(wf
        .blocks_v1_pending_card_actions("run-9b")
        .unwrap()
        .is_empty());

    // Open another unanswered card right before restart + late-No reversal.
    let _newer_card = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-newer-before-late-no".into(),
            run_id: "run-9b".into(),
            card_kind: "old_ai_running".into(),
            question_id: "old_ai".into(),
            step_id: "old_ai".into(),
            computer: "comp-9b".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();

    // Restart: drop `wf` and reopen from the same SQLite directory!
    drop(wf);
    let wf2 = open_wf(tmp.path());
    let late = wf2
        .blocks_v1_late_no(json!({ "run_id": "run-9b" }))
        .unwrap();
    assert_eq!(late["outcome"], "reverted_to_question_with_no");
    assert_eq!(late["reopened_card_id"], card_id_3);

    {
        let conn = Connection::open(&db_path).unwrap();
        let open_card_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_open_cards WHERE run_id = 'run-9b' AND answered = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            open_card_count, 1,
            "reversal must supersede any newer unanswered card so only 1 card is active"
        );
        let remaining_pending_words =
            choice_with_words::list_all_person_words_newest_first(&conn, "run-9b").unwrap();
        assert!(
            remaining_pending_words.is_empty(),
            "withdrawn words must be removed from pending AI instructions"
        );
        let drv_st = driver::load_driver_state(&conn, "run-9b").unwrap().unwrap();
        assert_eq!(drv_st.frames[0].stage_id, "s_look");
        let ans_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_answers WHERE run_id = 'run-9b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ans_count, 0, "non-yes onward answer must be deleted");
        let ref_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_refusals WHERE scope = 'run' AND scope_id = 'run-9b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(ref_count >= 1, "late_no must record durable refusal");
        let info_wishes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_wishes WHERE run_id = 'run-9b' AND as_info_only = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            info_wishes, 1,
            "withdrawn words must become an info-only wish"
        );
        let wish_pts: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_open_points WHERE run_id = 'run-9b' AND kind = 'wish' AND point_id LIKE 'wish:withdrawn-words:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(wish_pts, 1);
    }

    // 5. Re-answer cleanly, mark report in flight, and invoke late-No -> opens daemon-owned
    //    `late_no` card (readable via `blocks_v1.open_card` across reload!); clicking `stop_it`
    //    while a report is ALREADY in flight keeps the in-flight report intact AND keeps
    //    `late_no_stop_pressed = true` even after `clear_accepted_report` clears that earlier report!
    assert_eq!(
        wf2.blocks_v1_answer(json!({
            "card_id": card_id_3,
            "button_id": "revise_with_words",
            "words": "Second direction"
        }))
        .unwrap()["status"],
        "accepted"
    );
    {
        let mut conn = Connection::open(&db_path).unwrap();
        one_move::save_pending_report(&mut conn, "run-9b", r#"{"result":"done"}"#, "t5").unwrap();
        let _ = one_move::mark_report_in_flight(&mut conn, "run-9b", "b1", "t6").unwrap();
    }
    let held = wf2
        .blocks_v1_late_no(json!({ "run_id": "run-9b" }))
        .unwrap();
    assert_eq!(held["outcome"], "held_for_person_decision");
    assert_eq!(held["report_may_be_out"], true);
    let late_card_id = held["card_id"].as_str().unwrap().to_owned();
    let open_read = wf2
        .blocks_v1_get_open_card(json!({ "run_id": "run-9b" }))
        .unwrap();
    assert_eq!(open_read["card"]["card_id"], late_card_id);
    assert_eq!(open_read["card"]["card_kind"], "late_no");
    assert!(wf2
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-blocked-by-late-no".into(),
            run_id: "run-9b".into(),
            card_kind: "old_ai_running".into(),
            question_id: "old_ai".into(),
            step_id: "old_ai".into(),
            computer: "comp-9b".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .is_err());
    let stop_it = wf2
        .blocks_v1_answer(json!({ "card_id": late_card_id, "button_id": "stop_it" }))
        .unwrap();
    assert_eq!(stop_it["status"], "action_applied");
    assert_eq!(stop_it["action"], "stop_it");
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let st = one_move::load_state(&conn, "run-9b").unwrap();
        assert_eq!(
            one_move::next_outbound_action(&st),
            OutboundAction::SendStoppedReport
        );
        assert_eq!(
            st.pending_report.as_deref(),
            Some(r#"{"result":"done"}"#),
            "in-flight report must NOT be overwritten by Stop it"
        );
        let st_after_accept = one_move::clear_accepted_report(&mut conn, "run-9b", "t7").unwrap();
        assert!(st_after_accept.late_no_stop_pressed);
        assert!(st_after_accept.pending_report.is_none());
    }

    // 6. After stop, answering any open card returns `run_not_open`.
    let card2 = wf2
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-after-stop".into(),
            run_id: "run-9b".into(),
            card_kind: "old_ai_running".into(),
            question_id: "old_ai".into(),
            step_id: "old_ai".into(),
            computer: "comp-9b".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf2.blocks_v1_answer(json!({ "card_id": card2, "button_id": "look_again" }))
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
        (
            "before_ai_start",
            &["yes", "no", "try_again", "choose_another_ai", "end_the_run"],
        ),
        (
            "who_checks",
            &[
                "choose_another_ai",
                "same_model_fresh",
                "let_same_ai_check",
                "i_check_myself",
                "always_in_project",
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
            &[
                "try_again",
                "give_direction",
                "take_part",
                "go_on_without_it",
                "end_the_run",
            ],
        ),
        (
            "points_card",
            &["take_it_as_is", "work_on_it_again", "end_the_run"],
        ),
        ("late_no", &["stop_it", "let_it_finish"]),
        ("circle_limit", &["go_on", "end_the_run"]),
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

#[test]
fn pr9c_unified_answer_counters_block_end_concurrent_runs_refusals_and_behavioral_buttons() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("workflows.sqlite");
    let wf = open_wf(tmp.path());

    // Build a block with an `ask` step whose `retry` route increments loop counter `tries`
    // (limit 2 -> else end:limit_hit), sets state field `checked: true`, and whose `yes` ends the
    // block with `done` and whose `no` ends with `rejected`.
    let make_counter_block = |run_id: &str| {
        let mut settings = Map::new();
        settings.insert(
            "max_tries".into(),
            json!({ "type": "number", "default": 2 }),
        );
        ServerBlock {
            run_id: run_id.to_owned(),
            computer: "comp-9c".into(),
            flow: "counter-flow".into(),
            version: "1.0.0".into(),
            number: 1,
            definition: json!({
                "stage_id": "b_main",
                "options": ["done", "rejected", "limit_hit"],
                "state": {
                    "checked": { "type": "bool", "default": false }
                },
                "routes": {
                    "done": { "end": "completed" },
                    "rejected": { "end": "stopped" },
                    "limit_hit": { "end": "stopped" }
                },
                "inside": {
                    "stages": [
                        {
                            "stage_id": "q_gate",
                            "kind": "ask",
                            "who": "person",
                            "question": "q_gate",
                            "options": ["yes", "retry", "no"],
                            "no": "no",
                            "routes": {
                                "yes": { "set": { "checked": true }, "end": "done" },
                                "retry": { "loop": "tries", "goto": "q_gate", "else": { "end": "limit_hit" } },
                                "no": { "end": "rejected" }
                            }
                        }
                    ],
                    "loops": {
                        "tries": { "max": { "setting": "max_tries" } }
                    }
                }
            }),
            parts: Map::new(),
            settings,
            texts: Map::new(),
            ends_as_done: vec!["done".into()],
            inputs: Map::new(),
            initial_state: Map::new(),
        }
    };

    // 1. Concurrent runs of the SAME flow answering the SAME `question_id` never overwrite each
    //    other in `blocks_v1_answers` (Item 1), AND `blocks_v1.answer` runs `compute_transition`
    //    so counters, state fields, limits with `else`, and block endings all work (Item A)!
    for rid in ["run-conc-1", "run-conc-2"] {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, rid, LocalRunState::Open, "t0").unwrap();
        let blk = make_counter_block(rid);
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let _ = drv.init_or_resume_block(&blk, "t0").unwrap().unwrap();
    }
    let blk1 = make_counter_block("run-conc-1");
    let blk2 = make_counter_block("run-conc-2");

    // Open cards for both concurrent runs via `blocks_v1_open_card` with `block_json`.
    let open_counter_card = |rid: &str, cid: &str, blk: &ServerBlock| {
        wf.blocks_v1_open_card(OpenCardSpec {
            card_id: cid.into(),
            run_id: rid.into(),
            card_kind: "flow_question".into(),
            question_id: "q_gate".into(),
            step_id: "b_main/q_gate".into(),
            computer: "comp-9c".into(),
            flow: "counter-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: Some(serde_json::to_string(blk).unwrap()),
            card_display_json: Some(json!({ "title": "Approve work?" }).to_string()),
            buttons: vec![
                SavedCardButton {
                    id: "yes".into(),
                    is_yes: true,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "done".into(),
                    app_word: "Yes".into(),
                    label: "Yes".into(),
                },
                SavedCardButton {
                    id: "retry".into(),
                    is_yes: false,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "q_gate".into(),
                    app_word: "Work on it again".into(),
                    label: "Work on it again".into(),
                },
                SavedCardButton {
                    id: "no".into(),
                    is_yes: false,
                    is_no: true,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "rejected".into(),
                    app_word: "No".into(),
                    label: "No".into(),
                },
            ],
        })
        .unwrap()
    };

    let c1a = open_counter_card("run-conc-1", "c1-a", &blk1);
    let c2a = open_counter_card("run-conc-2", "c2-a", &blk2);

    // Run 1: click `retry` twice -> hits loop limit `else: { end: "limit_hit" }`!
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c1a, "button_id": "retry" }))
            .unwrap()["status"],
        "accepted"
    );
    let c1b = open_counter_card("run-conc-1", "c1-b", &blk1);
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c1b, "button_id": "retry" }))
            .unwrap()["status"],
        "accepted"
    );
    // Third retry exceeds max=2 -> `else` ends the block with `pending_end_result = Some("limit_hit")`!
    let c1c = open_counter_card("run-conc-1", "c1-c", &blk1);
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c1c, "button_id": "retry" }))
            .unwrap()["status"],
        "accepted"
    );
    // Run 2: click `no` (Item 2: records durable refusal), then reopen & click `yes` (clears refusal
    // AND sets `state.checked = true` AND sets `pending_end_result = Some("done")`)!
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c2a, "button_id": "no" }))
            .unwrap()["status"],
        "accepted"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        assert!(
            refusals::is_text_refused(&conn, "run-conc-2", "q_gate").unwrap(),
            "normal no must record durable text refusal"
        );
    }
    // Restore run-conc-2 active frame so we can answer `yes` and prove refusal is cleared + block ends.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut st = driver::load_driver_state(&conn, "run-conc-2")
            .unwrap()
            .unwrap();
        st.pending_end_result = None;
        st.frames = vec![driver::DriverFrame {
            map_name: "inside".into(),
            stage_id: "q_gate".into(),
        }];
        driver::save_driver_state(&mut conn, &st, "t2").unwrap();
    }
    let c2b = open_counter_card("run-conc-2", "c2-b", &blk2);
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c2b, "button_id": "yes" }))
            .unwrap()["status"],
        "accepted"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        assert!(
            !refusals::is_text_refused(&conn, "run-conc-2", "q_gate").unwrap(),
            "person yes must clear prior text refusal"
        );
        let st1 = driver::load_driver_state(&conn, "run-conc-1")
            .unwrap()
            .unwrap();
        assert_eq!(st1.pending_end_result.as_deref(), Some("limit_hit"));
        let st2 = driver::load_driver_state(&conn, "run-conc-2")
            .unwrap()
            .unwrap();
        assert_eq!(st2.pending_end_result.as_deref(), Some("done"));
        assert_eq!(st2.state.get("checked"), Some(&json!(true)));
        let total_ans: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_answers WHERE question_id = 'q_gate'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            total_ans, 5,
            "all 5 answers across both concurrent runs must coexist without overwriting"
        );
    }

    // 2. Item 3 (late-No takes the `no` route immediately!) & Item B (level answer is recorded in
    //    `blocks_v1_open_cards` and reversed by `blocks_v1_late_no`!).
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "run-lvl", LocalRunState::Open, "t0")
            .unwrap();
        let blk_lvl = make_counter_block("run-lvl");
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let mut st = drv.init_or_resume_block(&blk_lvl, "t0").unwrap().unwrap();
        struct LevelPort {
            last_shown: Option<approvals::LiveWorkSnapshot>,
        }
        impl driver::DriverPort for LevelPort {
            fn work_is_showable(&mut self, _: &str, _: &Value) -> bool {
                true
            }
            fn live_work_snapshot(
                &mut self,
                _: &str,
                _: &Value,
            ) -> Option<approvals::LiveWorkSnapshot> {
                self.last_shown.clone()
            }
            fn run_task(
                &mut self,
                _: &Value,
                _: &str,
            ) -> (
                tamma_workflows::blocks_v1::runner::AiStepReply,
                Option<String>,
            ) {
                unreachable!()
            }
            fn answer_question(
                &mut self,
                _: &Value,
                card: &approvals::ShownCard,
            ) -> approvals::CardAnswer {
                self.last_shown = Some(approvals::LiveWorkSnapshot {
                    version: card.shown_version,
                    digest: card.shown_digest.clone(),
                    open_points: card.open_points.clone(),
                });
                approvals::CardAnswer {
                    question_id: card.question_id.clone(),
                    choice: "yes".into(),
                    is_yes: true,
                    tick_checked: false,
                    words: None,
                    answered_by: approvals::Answerer::Level,
                    opens_new_point: false,
                }
            }
            fn run_look(&mut self, _: &Value) -> String {
                unreachable!()
            }
            fn run_record(&mut self, _: &Value) -> (String, String) {
                unreachable!()
            }
        }
        let mut lp = LevelPort { last_shown: None };
        let lvl_out = drv
            .step_once(
                &blk_lvl,
                &mut st,
                &mut lp,
                &[],
                restart_recovery::ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
            )
            .unwrap();
        assert!(
            matches!(lvl_out, DriverOutcome::BlockReportReady { .. }),
            "expected LevelPort answer to finish block, got {lvl_out:?}"
        );
    }
    let late_lvl = wf
        .blocks_v1_late_no(json!({ "run_id": "run-lvl" }))
        .unwrap();
    assert_eq!(late_lvl["outcome"], "reverted_to_question_with_no");
    assert_eq!(late_lvl["applied_no_choice"], "no");
    {
        let conn = Connection::open(&db_path).unwrap();
        let st = driver::load_driver_state(&conn, "run-lvl")
            .unwrap()
            .unwrap();
        assert_eq!(
            st.pending_end_result.as_deref(),
            Some("rejected"),
            "late-No on NotBegun must take the `no` route immediately"
        );
    }

    // 3. Item 9 (`EndTheRun` works on `ReportKept426` and `CannotAskNow`), Item 11 (missing `reads`
    //    step -> `work_showable = false`), and Items 7-8 (concrete DB mutations for `failed_step`,
    //    `circle_limit`, and `before_ai_start` buttons).
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(
            &mut conn,
            "run-426",
            LocalRunState::ReportKept426,
            "t0",
        )
        .unwrap();
        restart_recovery::upsert_local_run(&mut conn, "run-btns", LocalRunState::Open, "t0")
            .unwrap();
        let blk_b = make_counter_block("run-btns");
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let mut st = drv.init_or_resume_block(&blk_b, "t0").unwrap().unwrap();
        st.loops.insert("inside.tries".into(), 2);
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();
    }
    let c426 = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-426".into(),
            run_id: "run-426".into(),
            card_kind: "where_block_mismatch".into(),
            question_id: "where_block_mismatch".into(),
            step_id: "where_block_mismatch".into(),
            computer: "comp-9c".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c426, "button_id": "end_the_run" }))
            .unwrap()["status"],
        "action_applied",
        "EndTheRun must succeed on ReportKept426 runs"
    );

    // PR 9d Item 0 (CONTRACT line 171): a step in `reads` that made nothing yet in this run is
    // "not made" and does NOT make `work_showable = false`; its digest includes `not_made` so a
    // first version saved later changes the digest!
    let _c_missing = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-missing-read".into(),
            run_id: "run-btns".into(),
            card_kind: "flow_question".into(),
            question_id: "q_miss".into(),
            step_id: "b_main/q_miss".into(),
            computer: "comp-9c".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec!["b_main/never_saved".into()],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    let open_miss = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-btns" }))
        .unwrap();
    assert_eq!(open_miss["card"]["work_showable"], true);
    assert!(
        !open_miss["card"]["shown_digest"]
            .as_str()
            .unwrap_or("")
            .is_empty(),
        "not_made step must contribute to shown_digest"
    );

    // `before_ai_start` `yes` grants single-use start; `no` records durable ai_start refusal.
    let c_pre_yes = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-pre-yes".into(),
            run_id: "run-btns".into(),
            card_kind: "before_ai_start".into(),
            question_id: "before_ai_start".into(),
            step_id: "write".into(),
            computer: "comp-9c".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c_pre_yes, "button_id": "yes" }))
            .unwrap()["status"],
        "action_applied"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        assert!(refusals::consume_single_start_yes(&conn, "run-btns", "write").unwrap());
    }

    // PR 9d Item 7 (CONTRACT line 194): `circle_limit` `go_on` settles ONLY this standstill and
    // preserves all flow loop counters in driver state!
    let c_lim = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-lim".into(),
            run_id: "run-btns".into(),
            card_kind: "circle_limit".into(),
            question_id: "circle_limit".into(),
            step_id: "b_main/q_gate".into(),
            computer: "comp-9c".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c_lim, "button_id": "go_on" }))
            .unwrap()["status"],
        "action_applied"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        let st = driver::load_driver_state(&conn, "run-btns")
            .unwrap()
            .unwrap();
        assert_eq!(
            st.loops.get("inside.tries"),
            Some(&2),
            "circle_limit go_on must NOT wipe flow loop counters"
        );
    }

    // PR 9d Item 6 (CONTRACT line 182): `failed_step` `go_on_without_it` is refused when the
    // stage does not declare a `without_it` route, and NEVER overwrites `blocks_v1_texts`.
    let c_fail = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "card-fail".into(),
            run_id: "run-btns".into(),
            card_kind: "failed_step".into(),
            question_id: "failed_step".into(),
            step_id: "b_main/write".into(),
            computer: "comp-9c".into(),
            flow: "demo".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c_fail, "button_id": "go_on_without_it" }))
            .unwrap()["status"],
        "unknown_button",
        "go_on_without_it must be refused when stage declares no without_it route"
    );
}

#[test]
fn piece1_pr9d_all_items_behavioral_proof() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");

    let make_rich_block = |run_id: &str| ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-9d".into(),
        flow: "rich-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b_rich",
            "title": "Rich Block",
            "options": ["done", "stopped"],
            "state": {},
            "routes": {
                "done": { "end": "completed" },
                "stopped": { "end": "cancelled" }
            },
            "inside": {
                "loops": { "tries": { "max": { "setting": "max_tries" } } },
                "stages": [
                    {
                        "stage_id": "write",
                        "kind": "task",
                        "title": "Write Draft",
                        "work": "write_text",
                        "partly": ["a_part"],
                        "options": ["done", "a_part"],
                        "without_it": { "goto": "review" },
                        "routes": {
                            "done": { "goto": "review" },
                            "a_part": { "goto": "review" }
                        }
                    },
                    {
                        "stage_id": "review",
                        "kind": "ask",
                        "title": "Review Draft",
                        "question": "q_review",
                        "who": "person",
                        "reads": ["write", "not_made_yet"],
                        "no": "reject",
                        "options": ["ship_it", "take", "reject"],
                        "takes_words": { "take": "may_stay_empty" },
                        "routes": {
                            "ship_it": { "end": "done" },
                            "take": { "goto": "write" },
                            "reject": { "end": "stopped" }
                        }
                    }
                ]
            }
        }),
        parts: serde_json::Map::new(),
        settings: json!({
            "max_tries": { "type": "number", "default": 2 }
        })
        .as_object()
        .unwrap()
        .clone(),
        texts: json!({
            "q_review": {
                "text": "Should we ship this draft?",
                "options": {
                    "ship_it": "Ship to prod",
                    "take": "Revise draft",
                    "reject": "Cancel run"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone(),
        ends_as_done: vec!["done".into()],
        inputs: serde_json::Map::new(),
        initial_state: serde_json::Map::new(),
    };

    // --- Items 0, 1, 8, 11: route-derived `is_yes`, app words, rich card display, "not made",
    //     unshowable button filtering, and idempotent `step_once_interactive` ---
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "run-1", LocalRunState::Open, "t0").unwrap();
        let blk = make_rich_block("run-1");
        let mut st = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
        };
        st.frames[0].stage_id = "review".into();
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();
        safety::save_cleaned_version(
            &conn,
            "run-1",
            "b_rich/write",
            "Real draft body v1",
            &[],
            "t0",
        )
        .unwrap();
        open_points::save_step_work_and_points(
            &mut conn,
            "run-1",
            None,
            &[OpenPoint {
                run_id: "run-1".into(),
                point_id: "pt-check-1".into(),
                kind: approvals::OpenPointKind::Check,
                reason: "Needs second AI check".into(),
                subject_key: "b_rich/write".into(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            }],
            false,
            "t0",
        )
        .unwrap();

        struct ShowablePort(bool);
        impl driver::DriverPort for ShowablePort {
            fn work_is_showable(&mut self, _: &str, _: &Value) -> bool {
                self.0
            }
            fn run_task(
                &mut self,
                _: &Value,
                _: &str,
            ) -> (
                tamma_workflows::blocks_v1::runner::AiStepReply,
                Option<String>,
            ) {
                unreachable!()
            }
            fn answer_question(
                &mut self,
                _: &Value,
                _: &approvals::ShownCard,
            ) -> approvals::CardAnswer {
                unreachable!()
            }
            fn run_look(&mut self, _: &Value) -> String {
                unreachable!()
            }
            fn run_record(&mut self, _: &Value) -> (String, String) {
                unreachable!()
            }
        }

        let mut p_show = ShowablePort(true);
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out1 = drv
            .step_once_interactive(
                &blk,
                &mut st,
                &mut p_show,
                &[],
                &[],
                restart_recovery::ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
            )
            .unwrap();
        let card_id_1 = match out1 {
            DriverOutcome::WaitingForCard { card_id, .. } => card_id,
            other => panic!("expected WaitingForCard, got {other:?}"),
        };
        // Item 11: calling `step_once_interactive` a second time with unchanged content returns
        // the EXACT same `card_id` without superseding it!
        let out2 = drv
            .step_once_interactive(
                &blk,
                &mut st,
                &mut p_show,
                &[],
                &[],
                restart_recovery::ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t2",
            )
            .unwrap();
        assert_eq!(
            out2,
            DriverOutcome::WaitingForCard {
                card_id: card_id_1.clone(),
                question_id: "q_review".into(),
            }
        );

        // Item 1 (unshowable): `classify_ask_buttons` with `work_showable = false` removes `ship_it`!
        let map = blk.definition.get("inside").unwrap();
        let stage = &map["stages"][1];
        let unshowable_btns = BlockDriver::classify_ask_buttons(
            &blk,
            &st,
            map,
            "inside",
            1,
            stage,
            blk.texts.get("q_review"),
            false,
            &["b_rich/write".into()],
            &[],
            &[],
        )
        .unwrap();
        assert!(unshowable_btns.iter().all(|b| !b.is_yes));
        assert!(unshowable_btns.iter().any(|b| b.id == "reject"));
        assert!(unshowable_btns.iter().any(|b| b.id == "take"));
        assert!(!unshowable_btns.iter().any(|b| b.id == "ship_it"));
    }

    // Verify rich card display & route-derived `is_yes` via `blocks_v1_get_open_card`:
    let open = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-1" }))
        .unwrap();
    let card = &open["card"];
    assert_eq!(card["work_showable"], true);
    assert_eq!(card["display"]["question"], "Should we ship this draft?");
    assert_eq!(
        card["shown_open_points"][0]["reason"],
        "Needs second AI check"
    );
    assert_eq!(
        card["display"]["work_items"][0]["content"],
        "Real draft body v1"
    );
    assert_eq!(card["display"]["not_made_steps"][0], "b_rich/not_made_yet");
    let btns = card["buttons"].as_array().unwrap();
    let ship_btn = btns.iter().find(|b| b["id"] == "ship_it").unwrap();
    assert_eq!(
        ship_btn["is_yes"], true,
        "ship_it route ends non-stopped -> is_yes"
    );
    assert_eq!(ship_btn["label"], "Yes: Ship to prod");
    let take_btn = btns.iter().find(|b| b["id"] == "take").unwrap();
    assert_eq!(
        take_btn["is_yes"], false,
        "button named `take` that reworks `write` must NOT be is_yes"
    );
    assert_eq!(take_btn["app_word"], "Work on it again");
    let reject_btn = btns.iter().find(|b| b["id"] == "reject").unwrap();
    assert_eq!(reject_btn["is_no"], true);
    assert_eq!(reject_btn["app_word"], "No, end the run");

    // Item 0: saving a first version of `b_rich/not_made_yet` changes the digest -> `void_reask`!
    // Item 9: words on a void non-`no` answer (or `take` with words when points change) stay an open wish!
    {
        let conn = Connection::open(&db_path).unwrap();
        safety::save_cleaned_version(
            &conn,
            "run-1",
            "b_rich/not_made_yet",
            "First version!",
            &[],
            "t3",
        )
        .unwrap();
    }
    let cid_1 = card["card_id"].as_str().unwrap().to_owned();
    let reask = wf
        .blocks_v1_answer(json!({
            "card_id": cid_1,
            "button_id": "ship_it",
            "tick_checked": true
        }))
        .unwrap();
    assert_eq!(
        reask["status"], "void_reask",
        "first version of previously not_made step must void pending yes"
    );
    // Replacement card MUST refresh `work_items` and `not_made_steps` to match the new digest!
    let refreshed = wf
        .blocks_v1_get_open_card(json!({ "run_id": "run-1" }))
        .unwrap();
    assert_eq!(
        refreshed["card"]["display"]["work_items"][1]["content"],
        "First version!"
    );
    assert_eq!(
        refreshed["card"]["display"]["not_made_steps"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // --- Items 2, 3, 4: true LAST answer in late-No, `begun` reset on new answer, and "Stop it"
    //     on AiStartWritten reverting back to question with `no` instead of ending the run ---
    let cid_2 = reask["new_card_id"].as_str().unwrap().to_owned();
    // Simulate an earlier `AiStartWritten` before answering `cid_2`:
    {
        let conn = Connection::open(&db_path).unwrap();
        let mut ms = one_move::load_state(&conn, "run-1").unwrap();
        ms.begun = one_move::BegunState::AiStartWritten {
            step_id: "b_rich/write".into(),
        };
        one_move::save_state(&conn, &ms, "t4").unwrap();
    }
    // Answer `cid_2` with `ship_it` (with tick) -> Item 3 MUST reset `begun` to `NotBegun`!
    assert_eq!(
        wf.blocks_v1_answer(json!({
            "card_id": cid_2,
            "button_id": "ship_it",
            "tick_checked": true
        }))
        .unwrap()["status"],
        "accepted"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        let ms = one_move::load_state(&conn, "run-1").unwrap();
        assert_eq!(
            ms.begun,
            one_move::BegunState::NotBegun,
            "every accepted answer must reset begun to NotBegun"
        );
    }
    // Now mark `AiStartWritten` for the next step -> `blocks_v1_late_no` holds -> press `stop_it`:
    // Item 4: since NO report may be out, `stop_it` MUST go back to the question with `no`
    // (`reject` -> `pending_end_result = "stopped"`) and MUST NOT set `late_no_stop_pressed`!
    {
        let conn = Connection::open(&db_path).unwrap();
        let mut ms = one_move::load_state(&conn, "run-1").unwrap();
        ms.begun = one_move::BegunState::AiStartWritten {
            step_id: "b_rich/next_ai".into(),
        };
        one_move::save_state(&conn, &ms, "t5").unwrap();
    }
    let held = wf.blocks_v1_late_no(json!({ "run_id": "run-1" })).unwrap();
    assert_eq!(held["outcome"], "held_for_person_decision");
    assert_eq!(held["report_may_be_out"], false);
    let late_cid = held["card_id"].as_str().unwrap().to_owned();
    let stop_ai = wf
        .blocks_v1_answer(json!({ "card_id": late_cid, "button_id": "stop_it" }))
        .unwrap();
    assert_eq!(stop_ai["status"], "action_applied");
    assert_eq!(stop_ai["outcome"], "reverted_to_question_with_no");
    assert_eq!(stop_ai["applied_no_choice"], "reject");
    {
        let conn = Connection::open(&db_path).unwrap();
        let ms = one_move::load_state(&conn, "run-1").unwrap();
        assert!(
            !ms.late_no_stop_pressed,
            "Stop it on AiStartWritten must NOT set late_no_stop_pressed"
        );
        assert!(ms.pending_report.is_none());
    }
    // Item 2: pressing `blocks_v1_late_no` AGAIN now that the last answer is `reject` (a `no`)
    // MUST return `cannot_take_back_no_or_handover` and never skip to an older answer!
    let second_late = wf.blocks_v1_late_no(json!({ "run_id": "run-1" })).unwrap();
    assert_eq!(second_late["outcome"], "cannot_take_back_no_or_handover");

    // --- Item 5: `on_report_clearly_refused` sets `state: {}` AND accepted report with
    //     `late_no_stop_pressed` builds `stopped` report for the next open block ---
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut ms = one_move::load_state(&conn, "run-ref5").unwrap();
        ms.late_no_stop_pressed = true;
        ms.report_in_flight = true;
        ms.pending_report = Some(
            json!({
                "computer": "c",
                "run_id": "run-ref5",
                "flow": "f",
                "version": "1",
                "block": "b1",
                "number": 1,
                "result": "done",
                "state": { "x": 1 }
            })
            .to_string(),
        );
        one_move::save_state(&conn, &ms, "t0").unwrap();
        let after_ref = one_move::on_report_clearly_refused(&mut conn, "run-ref5", "t1").unwrap();
        let rep_v: Value =
            serde_json::from_str(after_ref.pending_report.as_deref().unwrap()).unwrap();
        assert_eq!(rep_v["result"], "stopped");
        assert_eq!(rep_v["state"], json!({}));

        // Accepted earlier report while `late_no_stop_pressed = true` -> next block builds `stopped`!
        let mut ms2 = one_move::load_state(&conn, "run-acc5").unwrap();
        ms2.late_no_stop_pressed = true;
        ms2.pending_report = Some(json!({"result": "done"}).to_string());
        one_move::save_state(&conn, &ms2, "t0").unwrap();
        let cleared = one_move::clear_accepted_report(&mut conn, "run-acc5", "t1").unwrap();
        assert!(cleared.late_no_stop_pressed);
        assert!(cleared.pending_report.is_none());
        let blk_next = make_rich_block("run-acc5");
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let _ = drv.init_or_resume_block(&blk_next, "t2").unwrap().unwrap();
        let ms2_after = one_move::load_state(&conn, "run-acc5").unwrap();
        let built: Value =
            serde_json::from_str(ms2_after.pending_report.as_deref().unwrap()).unwrap();
        assert_eq!(built["result"], "stopped");
        assert_eq!(built["state"], json!({}));
        assert_eq!(built["block"], "b_rich");
    }

    // --- Items 6, 7, 13: TakePart, GoOnWithoutIt, TryAgain, GiveDirection, WorkOnItAgain ---
    {
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "run-act", LocalRunState::Open, "t0")
            .unwrap();
        let blk = make_rich_block("run-act");
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let _ = drv.init_or_resume_block(&blk, "t0").unwrap().unwrap();
        safety::save_cleaned_version_with_part_flag(
            &conn,
            "run-act",
            "b_rich/write",
            "Original partial text kept intact",
            true,
            &[],
            "t0",
        )
        .unwrap();
        tamma_workflows::blocks_v1::step_progress::record_step_try(
            &mut conn,
            "run-act",
            "b_rich/write",
            None,
            3,
            "t0",
        )
        .unwrap();
        tamma_workflows::blocks_v1::step_progress::record_step_try(
            &mut conn,
            "run-act",
            "b_rich/write",
            None,
            3,
            "t0",
        )
        .unwrap();
    }
    let blk_act = make_rich_block("run-act");
    let blk_act_json = serde_json::to_string(&blk_act).unwrap();

    // 1. `TryAgain` resets `try_count` to 0:
    let c_try = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-try".into(),
            run_id: "run-act".into(),
            card_kind: "failed_step".into(),
            question_id: "failed_step".into(),
            step_id: "b_rich/write".into(),
            computer: "comp-9d".into(),
            flow: "rich-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: Some(blk_act_json.clone()),
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c_try, "button_id": "try_again" }))
            .unwrap()["status"],
        "action_applied"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        assert_eq!(
            tamma_workflows::blocks_v1::step_progress::get_step_try_state(
                &conn,
                "run-act",
                "b_rich/write"
            )
            .unwrap()
            .try_count,
            0
        );
    }

    // 2. `TakePart` preserves original partial text AND advances driver from `write` -> `review`!
    let c_part = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-part".into(),
            run_id: "run-act".into(),
            card_kind: "failed_step".into(),
            question_id: "failed_step".into(),
            step_id: "b_rich/write".into(),
            computer: "comp-9d".into(),
            flow: "rich-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: Some(blk_act_json.clone()),
            card_display_json: Some(json!({ "partial_option": "a_part" }).to_string()),
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c_part, "button_id": "take_part" }))
            .unwrap()["status"],
        "action_applied"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        let latest = safety::latest_version(&conn, "run-act", "b_rich/write")
            .unwrap()
            .unwrap();
        assert_eq!(
            latest.text, "Original partial text kept intact",
            "Take the part must NEVER overwrite real work with an app sentence"
        );
        let st = driver::load_driver_state(&conn, "run-act")
            .unwrap()
            .unwrap();
        assert_eq!(
            st.frames[0].stage_id, "review",
            "Take the part must advance along the partial route"
        );
    }

    // 3. `WorkOnItAgain` resets block to stage 0 (`write`), clears `loops`, and saves open-point reasons!
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut st = driver::load_driver_state(&conn, "run-act")
            .unwrap()
            .unwrap();
        st.loops.insert("inside.tries".into(), 2);
        st.pending_end_result = Some("done".into());
        driver::save_driver_state(&mut conn, &st, "t1").unwrap();
        open_points::save_step_work_and_points(
            &mut conn,
            "run-act",
            None,
            &[OpenPoint {
                run_id: "run-act".into(),
                point_id: "pt-rework".into(),
                kind: approvals::OpenPointKind::Check,
                reason: "Missing unit test coverage".into(),
                subject_key: "b_rich/write".into(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            }],
            false,
            "t1",
        )
        .unwrap();
    }
    let c_rework = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-rework".into(),
            run_id: "run-act".into(),
            card_kind: "points_card".into(),
            question_id: "points_card".into(),
            step_id: "b_rich".into(),
            computer: "comp-9d".into(),
            flow: "rich-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: Some(blk_act_json.clone()),
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c_rework, "button_id": "work_on_it_again" }))
            .unwrap()["status"],
        "action_applied"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        let st = driver::load_driver_state(&conn, "run-act")
            .unwrap()
            .unwrap();
        assert_eq!(st.frames[0].stage_id, "write");
        assert!(st.loops.is_empty());
        assert!(st.pending_end_result.is_none());
        let words =
            choice_with_words::list_all_person_words_newest_first(&conn, "run-act").unwrap();
        assert!(
            words
                .iter()
                .any(|(_, _, w)| w.contains("Missing unit test coverage")),
            "Work on it again must carry open-point reasons into next round's brief"
        );
    }

    // 4. `GoOnWithoutIt` advances along `without_it` (`write` -> `review`) WITHOUT overwriting text!
    let c_skip = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-skip".into(),
            run_id: "run-act".into(),
            card_kind: "failed_step".into(),
            question_id: "failed_step".into(),
            step_id: "b_rich/write".into(),
            computer: "comp-9d".into(),
            flow: "rich-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: Some(blk_act_json),
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": c_skip, "button_id": "go_on_without_it" }))
            .unwrap()["status"],
        "action_applied"
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        let latest = safety::latest_version(&conn, "run-act", "b_rich/write")
            .unwrap()
            .unwrap();
        assert_eq!(latest.text, "Original partial text kept intact");
        let st = driver::load_driver_state(&conn, "run-act")
            .unwrap()
            .unwrap();
        assert_eq!(st.frames[0].stage_id, "review");
    }

    // 5. Item 13: `GiveDirection` refused in a block with >1 non-stopped results!
    let mut multi_blk = make_rich_block("run-act");
    multi_blk.definition["routes"] = json!({
        "done": { "end": "completed" },
        "alt": { "end": "completed" },
        "stopped": { "end": "cancelled" }
    });
    let c_dir_denied = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-dir-denied".into(),
            run_id: "run-act".into(),
            card_kind: "failed_step".into(),
            question_id: "failed_step".into(),
            step_id: "b_rich/write".into(),
            computer: "comp-9d".into(),
            flow: "rich-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: Some(serde_json::to_string(&multi_blk).unwrap()),
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({
            "card_id": c_dir_denied,
            "button_id": "give_direction",
            "words": "Try a different approach"
        }))
        .unwrap()["status"],
        "unknown_button",
        "Give a direction must be refused in blocks with several non-stopped results"
    );
}
