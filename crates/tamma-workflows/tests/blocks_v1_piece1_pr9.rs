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

#[test]
fn daemon_owned_cards_enforce_real_disk_file_changes_open_points_single_answer_and_full_late_no() {
    let tmp = tempfile::tempdir().unwrap();
    let draft_file = tmp.path().join("draft.md");
    std::fs::write(&draft_file, "Version 1 on disk").unwrap();
    let db_path = tmp.path().join("workflows.sqlite");

    let open_wf = |dir: &std::path::Path| {
        let cfg = tamma_workflows::WorkflowsConfig::new(
            dir.to_path_buf(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
        wf.set_blocks_v1_private_values(vec!["priv-daemon-secret-42".to_owned()]);
        wf
    };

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
            buttons: vec![
                SavedCardButton {
                    id: "yes".into(),
                    is_yes: true,
                    is_no: false,
                    takes_words: "none".into(),
                    next_step: "s_done".into(),
                },
                SavedCardButton {
                    id: "revise_with_words".into(),
                    is_yes: false,
                    is_no: false,
                    takes_words: "must_be_filled".into(),
                    next_step: "s_draft".into(),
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
    //     `void_reask` (production disk hash detects outside change with zero mocks!).
    std::fs::write(&draft_file, "Modified from outside on disk!").unwrap();
    assert_eq!(
        wf.blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "yes",
            "tick_checked": true
        }))
        .unwrap()["status"],
        "void_reask"
    );

    // 3c. Restore `draft.md` to v1, then add an unseen open point -> STILL `void_reask`!
    std::fs::write(&draft_file, "Version 1 on disk").unwrap();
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
    assert_eq!(
        wf.blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "yes",
            "tick_checked": true
        }))
        .unwrap()["status"],
        "void_reask"
    );

    // 4. Answer with a non-yes onward choice + words (containing a daemon-owned private value),
    //    verify second click returns `already_answered`, restart (reopen DB), and invoke
    //    `blocks_v1_late_no` -> deletes answer, records refusal, converts withdrawn words into
    //    an info-only wish, restores driver cursor, and reopens card!
    let ans_revise = wf
        .blocks_v1_answer(json!({
            "card_id": card_id,
            "button_id": "revise_with_words",
            "words": "Fix priv-daemon-secret-42 please"
        }))
        .unwrap();
    assert_eq!(ans_revise["status"], "accepted");

    assert_eq!(
        wf.blocks_v1_answer(json!({ "card_id": card_id, "button_id": "yes" }))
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
    assert_eq!(late["reopened_card_id"], "card-q1");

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
    }

    // 5. Re-answer cleanly, then mark report in flight and invoke late-No -> opens daemon-owned
    //    `late_no` card; clicking `stop_it` builds a complete `stopped` report inside the daemon!
    assert_eq!(
        wf2.blocks_v1_answer(json!({
            "card_id": "card-q1",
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
    // Opening an ordinary card while `late_no_hold` is active must be refused so the late-No card
    // can never be superseded.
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
            buttons: vec![],
        })
        .is_err());
    let stop_it = wf2
        .blocks_v1_answer(json!({ "card_id": late_card_id, "button_id": "stop_it" }))
        .unwrap();
    assert_eq!(stop_it["status"], "action_applied");
    assert_eq!(stop_it["action"], "stop_it");
    {
        let conn = Connection::open(&db_path).unwrap();
        let st = one_move::load_state(&conn, "run-9b").unwrap();
        assert_eq!(
            one_move::next_outbound_action(&st),
            OutboundAction::SendStoppedReport
        );
        let rep: Value = serde_json::from_str(st.pending_report.as_deref().unwrap()).unwrap();
        assert_eq!(rep["computer"], "comp-9b");
        assert_eq!(rep["flow"], "demo");
        assert_eq!(rep["version"], "1.0.0");
        assert_eq!(rep["result"], "stopped");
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
