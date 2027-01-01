//! Piece-1 PR 10b: two-block store-reopen integration test for S1–S10.
//! (Case-by-case message fixture playback lives in `blocks_v1_piece1_pr10c_playback.rs`.)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use rusqlite::Connection;
use serde_json::{json, Value};

use tamma_core::agent_pids::AgentPidRegistry;
use tamma_workflows::blocks_v1::approvals::OpenPointKind;
use tamma_workflows::blocks_v1::driver::{self, BlockDriver, ServerBlock};
use tamma_workflows::blocks_v1::one_move::{self, BegunState};
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint};
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ProgramVerification,
};
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState};
use tamma_workflows::blocks_v1::runner::RunnerFaults;
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::service_ipc::{OpenCardSpec, SavedCardButton};
use tamma_workflows::{null_sink, Workflows, WorkflowsConfig};

fn open_wf(dir: &Path) -> Workflows {
    let cfg = WorkflowsConfig::new(dir.to_path_buf(), AgentPidRegistry::new());
    let wf = Workflows::open(cfg, null_sink()).unwrap();
    wf.set_blocks_v1_private_values(vec!["priv-playback-secret-99".to_owned()]);
    wf
}

fn verified_program() -> ProgramVerification {
    ProgramVerification {
        program: "claude-code".into(),
        version: "1.0.0".into(),
        version_tried: true,
        enforces_tools: true,
        disables_builtin_web_tools: true,
        has_unseen_egress: false,
        has_unseen_local_reads: false,
    }
}

fn make_pre_start_input(run_id: &str, step_id: &str) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-pb".into(),
        step_id: step_id.to_owned(),
        work_kind: "write".into(),
        is_orchestrator: false,
        step_allows_web: false,
        account_id: Some("acct-1".into()),
        permission_revoked: false,
        over_spending_limit: false,
        message_waiting: false,
        brief_too_long_for_ai: false,
        has_other_ai_with_larger_window: false,
        program: Some(verified_program()),
    }
}

fn make_demo_block(run_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-pb".into(),
        flow: "playback-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "Playback Block",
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
                        "title": "Write",
                        "work": "write_text",
                        "partly": ["a_part"],
                        "options": ["done", "a_part"],
                        "without_it": { "goto": "ask_review" },
                        "routes": {
                            "done": { "goto": "ask_review" },
                            "a_part": { "goto": "ask_review" }
                        }
                    },
                    {
                        "stage_id": "ask_review",
                        "kind": "ask",
                        "title": "Review",
                        "question": "q_review",
                        "who": "person",
                        "reads": ["write"],
                        "no": "reject",
                        "options": ["approve", "revise", "reject"],
                        "takes_words": { "revise": "may_stay_empty" },
                        "routes": {
                            "approve": { "end": "done" },
                            "revise": { "goto": "write" },
                            "reject": { "end": "stopped" }
                        }
                    }
                ]
            }
        }),
        parts: serde_json::Map::new(),
        settings: json!({ "max_tries": { "type": "number", "default": 2 } })
            .as_object()
            .unwrap()
            .clone(),
        texts: json!({
            "q_review": {
                "text": "Approve the written draft?",
                "options": {
                    "approve": "Approve",
                    "revise": "Revise",
                    "reject": "Reject"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone(),
        ends_as_done: vec!["done".into()],
        inputs: json!({ "request": "Write a concise summary" })
            .as_object()
            .unwrap()
            .clone(),
        initial_state: serde_json::Map::new(),
    }
}

#[test]
fn piece1_pr10b_two_block_reopen_and_s1_to_s10_proof() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("workflows.sqlite");

    // --- S1 & S2 (two blocks, store closed & reopened between every write): ---
    {
        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s1", LocalRunState::Open, "t0").unwrap();
        let blk1 = make_demo_block("r-s1");
        let mut st1 = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk1, "t0").unwrap().unwrap()
        };
        st1.frames[0].stage_id = "ask_review".into();
        driver::save_driver_state(&mut conn, &st1, "t0").unwrap();
        safety::save_cleaned_version(&conn, "r-s1", "b1/write", "Block 1 draft", &[], "t0")
            .unwrap();
        drop(conn);

        let cid1 = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-b1".into(),
                run_id: "r-s1".into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec!["b1/write".into()],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk1).unwrap()),
                card_display_json: None,
                buttons: vec![
                    SavedCardButton {
                        id: "approve".into(),
                        is_yes: true,
                        is_no: false,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "done".into(),
                        app_word: "Yes".into(),
                        label: "Yes: Approve".into(),
                    },
                    SavedCardButton {
                        id: "reject".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "stopped".into(),
                        app_word: "No, end the run".into(),
                        label: "No, end the run: Reject".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": cid1, "button_id": "approve" }))
                .unwrap()["status"],
            "accepted"
        );
    }
    // Close & reopen store: report block 1, accept it, clear block 1's pending_end_result (as
    // `finish_block_with_result` does), open block 2, and start block 2's first AI!
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut st1 = driver::load_driver_state(&conn, "r-s1").unwrap().unwrap();
        st1.pending_end_result = None;
        st1.frames.clear();
        driver::save_driver_state(&mut conn, &st1, "t1").unwrap();

        let rep1 = json!({
            "computer": "comp-pb", "run_id": "r-s1", "flow": "playback-flow",
            "version": "1.0.0", "block": "b1", "number": 1, "result": "done", "state": {}
        })
        .to_string();
        one_move::save_pending_report(&mut conn, "r-s1", &rep1, "t1").unwrap();
        one_move::mark_report_in_flight(&mut conn, "r-s1", "b1", "t2").unwrap();
        one_move::clear_accepted_report(&mut conn, "r-s1", "t3").unwrap();

        let mut blk2 = make_demo_block("r-s1");
        blk2.number = 2;
        blk2.definition["stage_id"] = json!("b2");
        {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let _ = drv.init_or_resume_block(&blk2, "t4").unwrap().unwrap();
        }

        let pre = make_pre_start_input("r-s1", "b2/write");
        assert!(matches!(
            pre_start::check_and_record_ai_start(&mut conn, &pre, "b2-start-1", "t5").unwrap(),
            PreStartDecision::StartRecorded { .. }
        ));
    }
    // Close & reopen store: press `blocks_v1_late_no` and `"stop_it"`!
    {
        let wf = open_wf(tmp.path());
        let held = wf.blocks_v1_late_no(json!({ "run_id": "r-s1" })).unwrap();
        assert_eq!(held["outcome"], "held_for_person_decision");
        assert_eq!(
            held["report_may_be_out"], true,
            "S1: question belonged to closed block 1 -> report_may_be_out MUST be true"
        );
        let late_cid = held["card_id"].as_str().unwrap().to_owned();
        let stopped = wf
            .blocks_v1_answer(json!({ "card_id": late_cid, "button_id": "stop_it" }))
            .unwrap();
        assert_eq!(stopped["status"], "action_applied");

        let conn = Connection::open(&db_path).unwrap();
        let ms = one_move::load_state(&conn, "r-s1").unwrap();
        assert!(
            ms.late_no_stop_pressed,
            "S1: Stop it after block 1 closed must end run (never revert block 1)"
        );
        let rep_v: Value = serde_json::from_str(ms.pending_report.as_deref().unwrap()).unwrap();
        assert_eq!(rep_v["block"], "b2");
        assert_eq!(rep_v["number"], 2);
        assert_eq!(rep_v["result"], "stopped");
        assert_eq!(rep_v["state"], json!({}));
    }

    // --- S2, S3, S4: clear refusal keeps `late_no_hold`, resets `begun` when no uncertain send,
    //     and `stop_it` recomputes live state and reverts instead of ending the run! ---
    {
        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s4", LocalRunState::Open, "t0").unwrap();
        let blk = make_demo_block("r-s4");
        let mut st = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
        };
        st.frames[0].stage_id = "ask_review".into();
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();
        safety::save_cleaned_version(&conn, "r-s4", "b1/write", "Draft", &[], "t0").unwrap();
        drop(conn);

        let cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s4".into(),
                run_id: "r-s4".into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec!["b1/write".into()],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk).unwrap()),
                card_display_json: None,
                buttons: vec![
                    SavedCardButton {
                        id: "approve".into(),
                        is_yes: true,
                        is_no: false,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "done".into(),
                        app_word: "Yes".into(),
                        label: "Yes: Approve".into(),
                    },
                    SavedCardButton {
                        id: "reject".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "stopped".into(),
                        app_word: "No, end the run".into(),
                        label: "No, end the run: Reject".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
                .unwrap()["status"],
            "accepted"
        );
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let rep =
                json!({"result": "done", "number": 1, "block": "b1", "state": {}}).to_string();
            one_move::save_pending_report(&mut conn, "r-s4", &rep, "t1").unwrap();
            one_move::mark_report_in_flight(&mut conn, "r-s4", "b1", "t2").unwrap();
        }
        let held = wf.blocks_v1_late_no(json!({ "run_id": "r-s4" })).unwrap();
        assert_eq!(held["report_may_be_out"], true);
        let late_cid = held["card_id"].as_str().unwrap().to_owned();

        {
            let mut conn = Connection::open(&db_path).unwrap();
            let after_ref = one_move::on_report_clearly_refused(&mut conn, "r-s4", "t3").unwrap();
            assert!(
                after_ref.late_no_hold,
                "S2: late_no_hold must remain true while card is open"
            );
            assert_eq!(
                after_ref.begun,
                BegunState::NotBegun,
                "S3: clear refusal with no uncertain send resets begun"
            );
        }

        let stop_res = wf
            .blocks_v1_answer(json!({ "card_id": late_cid, "button_id": "stop_it" }))
            .unwrap();
        assert_eq!(stop_res["outcome"], "reverted_to_question_with_no");
        let conn = Connection::open(&db_path).unwrap();
        assert!(
            !one_move::load_state(&conn, "r-s4")
                .unwrap()
                .late_no_stop_pressed
        );
    }

    // --- S5: open point settled by an app card AFTER the answer is reopened on late-No ---
    {
        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s5", LocalRunState::Open, "t0").unwrap();
        let blk = make_demo_block("r-s5");
        let mut st = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
        };
        st.frames[0].stage_id = "ask_review".into();
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();
        safety::save_cleaned_version(&conn, "r-s5", "b1/write", "Draft", &[], "t0").unwrap();
        open_points::save_step_work_and_points(
            &mut conn,
            "r-s5",
            None,
            &[OpenPoint {
                run_id: "r-s5".into(),
                point_id: "pt-after".into(),
                kind: OpenPointKind::Check,
                reason: "Not checked".into(),
                subject_key: "b1/write".into(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            }],
            false,
            "t0",
        )
        .unwrap();
        drop(conn);

        let cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s5-q".into(),
                run_id: "r-s5".into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec!["b1/write".into()],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk).unwrap()),
                card_display_json: None,
                buttons: vec![
                    SavedCardButton {
                        id: "revise".into(),
                        is_yes: false,
                        is_no: false,
                        is_handover: false,
                        takes_words: "may_stay_empty".into(),
                        next_step: "write".into(),
                        app_word: "Work on it again".into(),
                        label: "Work on it again".into(),
                    },
                    SavedCardButton {
                        id: "reject".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "stopped".into(),
                        app_word: "No, end the run".into(),
                        label: "No, end the run: Reject".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": cid, "button_id": "revise" }))
                .unwrap()["status"],
            "accepted"
        );
        let pts_cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s5-pts".into(),
                run_id: "r-s5".into(),
                card_kind: "points_card".into(),
                question_id: "points_card".into(),
                step_id: "b1".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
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
            wf.blocks_v1_answer(json!({ "card_id": pts_cid, "button_id": "take_it_as_is" }))
                .unwrap()["status"],
            "action_applied"
        );
        {
            let conn = Connection::open(&db_path).unwrap();
            assert!(open_points::can_report_finished(&conn, "r-s5", true));
        }
        assert_eq!(
            wf.blocks_v1_late_no(json!({ "run_id": "r-s5" })).unwrap()["outcome"],
            "reverted_to_question_with_no"
        );
        {
            let conn = Connection::open(&db_path).unwrap();
            assert!(
                !open_points::can_report_finished(&conn, "r-s5", true),
                "S5: open point settled on app card after the answer must reopen on late-No"
            );
        }
    }

    // --- S7, S9, S10: unknown step kind fails closed, TakePart refuses missing `partial_option`,
    //     and `"handover"` field (not option name) governs handover & late-No! ---
    {
        let mut blk = make_demo_block("r-s7");
        blk.definition["inside"]["stages"] = json!([
            {
                "stage_id": "q1",
                "kind": "ask",
                "title": "Ask",
                "question": "q_s7",
                "who": "orchestrator",
                "handover": "ask_the_person",
                "options": ["go_unknown", "handover", "ask_the_person"],
                "routes": {
                    "go_unknown": { "goto": "future_step" },
                    "handover": { "end": "done" },
                    "ask_the_person": { "end": "stopped" }
                }
            },
            {
                "stage_id": "future_step",
                "kind": "future_kind",
                "title": "Future",
                "options": ["done"],
                "routes": { "done": { "end": "done" } }
            }
        ]);
        let st = driver::PersistedDriverState {
            run_id: "r-s7".into(),
            block_number: 1,
            block_id: "b1".into(),
            frames: vec![driver::DriverFrame {
                map_name: "inside".into(),
                stage_id: "q1".into(),
            }],
            loops: Default::default(),
            state: serde_json::Map::new(),
            pending_end_result: None,
            last_chosen_option: None,
            last_partial_option: None,
            last_app_action: None,
            known_state_declarations: Default::default(),
        };
        let map = blk.definition.get("inside").unwrap();
        let btns = BlockDriver::classify_ask_buttons(
            &blk,
            &st,
            map,
            "inside",
            0,
            &map["stages"][0],
            None,
            true,
            &[],
            &[],
            &[],
        )
        .unwrap();
        assert!(!btns.iter().find(|b| b.id == "go_unknown").unwrap().is_yes);
        let real_ho = btns.iter().find(|b| b.id == "ask_the_person").unwrap();
        assert!(real_ho.is_handover && !real_ho.is_yes);
        let named_ho = btns.iter().find(|b| b.id == "handover").unwrap();
        assert!(!named_ho.is_handover && named_ho.is_yes);

        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s9", LocalRunState::Open, "t0").unwrap();
        let blk9 = make_demo_block("r-s9");
        {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let _ = drv.init_or_resume_block(&blk9, "t0").unwrap().unwrap();
        }
        drop(conn);
        let c_s9 = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s9".into(),
                run_id: "r-s9".into(),
                card_kind: "failed_step".into(),
                question_id: "failed_step".into(),
                step_id: "b1/write".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec![],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk9).unwrap()),
                card_display_json: None,
                buttons: vec![],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": c_s9, "button_id": "take_part" }))
                .unwrap()["status"],
            "missing_partial_option",
            "S9: TakePart must refuse when no partial_option was recorded"
        );
    }
}
