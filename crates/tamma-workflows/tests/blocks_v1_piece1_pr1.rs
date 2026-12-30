//! Integration tests for `blocks.v1` piece 1, PR 1 (guarantees 1–5):
//! 1. `old-or-unknown` (plus `SUPPORTED_BLOCKS_V1_PIECE == 0` gate & explicit allowlist)
//! 2. `safety-floor`
//! 3. `yes-to-what-was-shown`
//! 4. `one-move` (including crash/reopen invariants)
//! 5. `a-no-holds`
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;

use rusqlite::Connection;
use serde_json::{json, Value};

use tamma_workflows::blocks_v1::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, OpenPointKind, OpenPointSnapshot,
    ShownCard,
};
use tamma_workflows::blocks_v1::one_move::{
    self, BegunState, EventPriority, LateNoOutcome, OutboundAction,
};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::validator::{self, OpenRunEntry, OpenRunsParse, ServerErrorAction};
use tamma_workflows::blocks_v1::{SUPPORTED_BLOCKS_V1_PIECE, UNSUPPORTED_MESSAGE};

fn valid_piece1_flow() -> Value {
    json!({
        "form": "blocks.v1",
        "form_version": "4.0",
        "piece": 1,
        "workflow_id": "sample-design",
        "outcomes": ["done", "stopped"],
        "says_done": ["done"],
        "on_message": "beside",
        "stages": [
            {
                "stage_id": "draft",
                "options": ["ready", "stopped"],
                "routes": {
                    "ready": "next",
                    "stopped": {"end": "stopped"}
                },
                "state": {},
                "inside": {
                    "stages": [
                        {
                            "stage_id": "write_doc",
                            "kind": "task",
                            "work": "write",
                            "allowed_tools": ["read_file", "write_file"],
                            "done_when": "document",
                            "options": ["ok", "failed", "not_allowed"],
                            "routes": {
                                "ok": {"end": "ready"},
                                "not_allowed": {"end": "stopped"}
                            }
                        }
                    ]
                }
            },
            {
                "stage_id": "review",
                "options": ["approved", "stopped"],
                "routes": {
                    "approved": {"end": "done"},
                    "stopped": {"end": "stopped"}
                },
                "state": {},
                "inside": {
                    "stages": [
                        {
                            "stage_id": "ask_person",
                            "kind": "ask",
                            "who": "person",
                            "question": "approve_doc",
                            "no": "reject",
                            "options": ["accept", "reject"],
                            "routes": {
                                "accept": {"end": "approved"},
                                "reject": {"end": "stopped"}
                            }
                        }
                    ]
                }
            }
        ]
    })
}

#[test]
fn supported_piece_zero_refuses_every_blocks_v1_flow() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let flow = valid_piece1_flow();
    let err = validator::check_start_allowed(&flow).unwrap_err();
    assert_eq!(err.code, "not_built_yet");
    assert_eq!(err.message, UNSUPPORTED_MESSAGE);
}

#[test]
fn piece1_allowlist_accepts_valid_and_refuses_later_pieces_unknowns_and_odd_values() {
    let valid = valid_piece1_flow();
    validator::validate_flow_for_piece(&valid, 1).unwrap();

    // Wrong form version.
    let mut bad_ver = valid.clone();
    bad_ver["form_version"] = json!("3.9.2");
    assert_eq!(
        validator::validate_flow_for_piece(&bad_ver, 1)
            .unwrap_err()
            .code,
        "other_form_version"
    );

    // Later piece declared explicitly.
    let mut p2 = valid.clone();
    p2["piece"] = json!(2);
    assert_eq!(
        validator::validate_flow_for_piece(&p2, 1).unwrap_err().code,
        "not_built_yet"
    );

    // Does not trust `piece: 1` when an action (`do`, `action`, `actions`, state `action`) appears.
    let mut with_do = valid.clone();
    with_do["stages"][0]["inside"]["stages"][0] = json!({
        "stage_id": "act",
        "kind": "do",
        "actions": ["commit"],
        "options": ["ok"],
        "routes": {"ok": {"end": "ready"}}
    });
    assert_eq!(
        validator::validate_flow_for_piece(&with_do, 1)
            .unwrap_err()
            .code,
        "not_built_yet"
    );

    let mut with_state_action = valid.clone();
    with_state_action["stages"][0]["state"] = json!({
        "pr_num": {"type": "number", "min": 0, "max": 100, "default": 0, "action": "create_pr", "used_by": ["draft"], "why": "track"}
    });
    assert_eq!(
        validator::validate_flow_for_piece(&with_state_action, 1)
            .unwrap_err()
            .code,
        "not_built_yet"
    );

    // Unknown field at every depth: flow, block, inside, step.
    let mut unk_flow = valid.clone();
    unk_flow["surprise"] = json!(1);
    assert_eq!(
        validator::validate_flow_for_piece(&unk_flow, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    let mut unk_block = valid.clone();
    unk_block["stages"][0]["extra_block"] = json!(true);
    assert_eq!(
        validator::validate_flow_for_piece(&unk_block, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    let mut unk_inside = valid.clone();
    unk_inside["stages"][0]["inside"]["extra_inside"] = json!(true);
    assert_eq!(
        validator::validate_flow_for_piece(&unk_inside, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    let mut unk_step = valid.clone();
    unk_step["stages"][0]["inside"]["stages"][0]["extra_step"] = json!(true);
    assert_eq!(
        validator::validate_flow_for_piece(&unk_step, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    // Unknown fields inside settings, state, loops, and route objects are also rejected.
    let mut unk_setting = valid.clone();
    unk_setting["settings"] = json!({"retries": {"default": 2, "extra": true}});
    assert_eq!(
        validator::validate_flow_for_piece(&unk_setting, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    let mut unk_state = valid.clone();
    unk_state["stages"][0]["state"] = json!({
        "flag": {"type": "bool", "default": false, "used_by": ["draft"], "why": "test", "extra": 1}
    });
    assert_eq!(
        validator::validate_flow_for_piece(&unk_state, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    let mut unk_loop = valid.clone();
    unk_loop["stages"][0]["inside"]["loops"] = json!({
        "tries": {"max": {"setting": "retries"}, "extra": true}
    });
    assert_eq!(
        validator::validate_flow_for_piece(&unk_loop, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    let mut bad_route = valid.clone();
    bad_route["stages"][0]["routes"]["ready"] = json!({"bogus": "x"});
    assert_eq!(
        validator::validate_flow_for_piece(&bad_route, 1)
            .unwrap_err()
            .code,
        "bad_way"
    );

    let mut unk_route_field = valid.clone();
    unk_route_field["stages"][0]["routes"]["ready"] = json!({"end": "done", "extra": 1});
    assert_eq!(
        validator::validate_flow_for_piece(&unk_route_field, 1)
            .unwrap_err()
            .code,
        "unknown_field"
    );

    // Malformed route operands (`goto` object, `end` null, invalid `if` operands) are rejected.
    let mut bad_goto = valid.clone();
    bad_goto["stages"][0]["routes"]["ready"] = json!({"goto": {"bogus": true}});
    assert_eq!(
        validator::validate_flow_for_piece(&bad_goto, 1)
            .unwrap_err()
            .code,
        "wrong_type"
    );

    let mut bad_end = valid.clone();
    bad_end["stages"][0]["routes"]["ready"] = json!({"end": null});
    assert_eq!(
        validator::validate_flow_for_piece(&bad_end, 1)
            .unwrap_err()
            .code,
        "wrong_type"
    );

    let mut bad_if_operand = valid.clone();
    bad_if_operand["stages"][0]["routes"]["ready"] = json!({
        "if": {"field": {"nested": 1}, "is": true},
        "then": "next",
        "else": {"end": "stopped"}
    });
    assert_eq!(
        validator::validate_flow_for_piece(&bad_if_operand, 1)
            .unwrap_err()
            .code,
        "bad_test"
    );

    // Closed `done_when`: only `"document"` is accepted.
    let mut bad_done_when = valid.clone();
    bad_done_when["stages"][0]["inside"]["stages"][0]["done_when"] = json!("changed_files");
    assert_eq!(
        validator::validate_flow_for_piece(&bad_done_when, 1)
            .unwrap_err()
            .code,
        "bad_done_when"
    );

    // Single-block flow requires piece 3.
    let mut one_block = valid.clone();
    one_block["stages"].as_array_mut().unwrap().pop();
    assert_eq!(
        validator::validate_flow_for_piece(&one_block, 1)
            .unwrap_err()
            .code,
        "not_built_yet"
    );

    // Odd values: >32-bit integer and zero byte both return `wrong_type`.
    let mut big_num = valid.clone();
    big_num["piece"] = json!(3_000_000_000i64);
    assert_eq!(
        validator::validate_flow_for_piece(&big_num, 1)
            .unwrap_err()
            .code,
        "wrong_type"
    );
    assert_eq!(
        validator::check_raw_json_odd_values("{\"a\":\"x\0y\"}")
            .unwrap_err()
            .code,
        "wrong_type"
    );

    // `box_that_asks`: asking block with >1 non-stopped option is refused; reopening with a new
    // number is refused; reopening with the same number (after restart) is allowed.
    let ask_block = &valid["stages"][1];
    let mut seen = HashSet::new();
    assert!(validator::check_box_that_asks(ask_block, 2, false, &seen).unwrap());
    seen.insert(("review".into(), 2));
    assert!(validator::check_box_that_asks(ask_block, 2, true, &seen).unwrap());
    assert_eq!(
        validator::check_box_that_asks(ask_block, 3, true, &seen)
            .unwrap_err()
            .code,
        "box_that_asks"
    );
    let mut two_results = ask_block.clone();
    two_results["options"] = json!(["approved", "rejected", "stopped"]);
    assert_eq!(
        validator::check_box_that_asks(&two_results, 2, false, &HashSet::new())
            .unwrap_err()
            .code,
        "box_that_asks"
    );

    // Server list / error semantics (r14–r18).
    assert_eq!(
        validator::parse_open_runs(&json!({"other": 1})).unwrap(),
        OpenRunsParse::MissingRunsField
    );
    assert_eq!(
        validator::parse_open_runs(&json!({"runs": [{"run_id": "r-damaged"}]})).unwrap(),
        OpenRunsParse::Entries(vec![OpenRunEntry::Unreadable {
            run_id: "r-damaged".into()
        }])
    );
    assert_eq!(
        validator::classify_server_error("report", 426, None),
        ServerErrorAction::KeepForAppUpdate
    );
    assert_eq!(
        validator::classify_server_error("where", 404, Some("unknown_run")),
        ServerErrorAction::KeepRunAsIsCannotConfirmEnded
    );
}

#[test]
fn safety_floor_scrubs_private_values_fails_closed_on_uncleanable_and_prepends_refusals() {
    let conn = Connection::open_in_memory().unwrap();
    safety::ensure_tables(&conn).unwrap();

    let privates = vec!["my-secret-value-42".to_owned()];
    let saved = safety::save_cleaned_version(
        &conn,
        "run-1",
        "draft",
        "Hello my-secret-value-42 and token ghp_1234567890abcdef",
        &privates,
        "2026-12-29T00:00:00Z",
    )
    .unwrap();
    assert_eq!(saved.version, 1);
    assert!(!saved.text.contains("my-secret-value-42"));
    assert!(!saved.text.contains("ghp_1234567890abcdef"));
    assert_eq!(
        safety::latest_version(&conn, "run-1", "draft")
            .unwrap()
            .unwrap(),
        saved
    );

    // Short token prefix followed later by a real secret still scrubs the real secret.
    let short_then_real =
        safety::scan_and_clean("mention ghp_short then real ghp_1234567890abcdef", &[]).unwrap();
    assert!(short_then_real.text.contains("ghp_short"));
    assert!(!short_then_real.text.contains("ghp_1234567890abcdef"));

    // Uncleanable text (NUL byte or unterminated PEM block) fails closed and is never saved.
    assert!(safety::scan_and_clean("bad\0text", &[]).is_err());
    assert!(safety::scan_and_clean("-----BEGIN PRIVATE KEY-----\nabc", &[]).is_err());

    // Brief prepends recorded refusals separately from the cleaned body.
    let brief = safety::build_safe_brief(
        "Use my-secret-value-42",
        &["No to pushing to main".to_owned()],
        &privates,
    )
    .unwrap();
    assert!(brief.text.starts_with("Recorded refusals for this run"));
    assert!(brief.text.contains("- No to pushing to main"));
    assert!(!brief.text.contains("my-secret-value-42"));
}

#[test]
fn yes_to_what_was_shown_enforces_unshowable_staleness_and_tick_limits() {
    let conn = Connection::open_in_memory().unwrap();
    approvals::ensure_tables(&conn).unwrap();

    let pt_check = OpenPointSnapshot {
        point_id: "pt-check".into(),
        kind: OpenPointKind::Check,
        version: 1,
    };
    let pt_unreadable = OpenPointSnapshot {
        point_id: "pt-msg".into(),
        kind: OpenPointKind::UnreadableMessage,
        version: 1,
    };

    let card = ShownCard {
        question_id: "q-1".into(),
        run_id: "run-1".into(),
        step_id: "review".into(),
        shown_version: 1,
        shown_digest: "abc".into(),
        work_showable: true,
        open_points: vec![pt_check.clone(), pt_unreadable.clone()],
        is_points_card: false,
        tick_default: false,
    };
    let live = LiveWorkSnapshot {
        version: 1,
        digest: "abc".into(),
        open_points: vec![pt_check.clone(), pt_unreadable.clone()],
    };

    // Level or Orchestrator cannot accept while open points exist.
    let level_ans = CardAnswer {
        question_id: "q-1".into(),
        choice: "accept".into(),
        is_yes: true,
        tick_checked: false,
        words: None,
        answered_by: Answerer::Level,
        opens_new_point: false,
    };
    assert!(matches!(
        approvals::validate_and_record_answer(&conn, &card, &level_ans, &live, "done", "t1")
            .unwrap(),
        AnswerOutcome::RefusedNeedsPerson { .. }
    ));

    // Unshowable work is refused for yes, tick, level, and Orchestrator.
    let mut unshowable = card.clone();
    unshowable.work_showable = false;
    let person_yes = CardAnswer {
        answered_by: Answerer::Person,
        tick_checked: true,
        ..level_ans.clone()
    };
    assert_eq!(
        approvals::validate_and_record_answer(&conn, &unshowable, &person_yes, &live, "done", "t1")
            .unwrap(),
        AnswerOutcome::RefusedUnshowable
    );

    // Content changed before saving -> VoidReask.
    let mut changed_live = live.clone();
    changed_live.version = 2;
    assert_eq!(
        approvals::validate_and_record_answer(
            &conn,
            &card,
            &person_yes,
            &changed_live,
            "done",
            "t1"
        )
        .unwrap(),
        AnswerOutcome::VoidReask {
            reason: "content_changed"
        }
    );

    // Stale non-yes answer with tick checked is also voided so it cannot settle points on newer work.
    let stale_non_yes_tick = CardAnswer {
        question_id: "q-1".into(),
        choice: "rework".into(),
        is_yes: false,
        tick_checked: true,
        words: None,
        answered_by: Answerer::Person,
        opens_new_point: false,
    };
    assert_eq!(
        approvals::validate_and_record_answer(
            &conn,
            &card,
            &stale_non_yes_tick,
            &changed_live,
            "rework",
            "t1"
        )
        .unwrap(),
        AnswerOutcome::VoidReask {
            reason: "content_changed"
        }
    );

    // Person says yes with tick on normal card: settles `pt-check`, NEVER settles `UnreadableMessage`.
    assert_eq!(
        approvals::validate_and_record_answer(&conn, &card, &person_yes, &live, "done", "t1")
            .unwrap(),
        AnswerOutcome::Accepted {
            next_step: "done".into(),
            settled_point_ids: vec!["pt-check".into()],
            unsettled_point_ids: vec!["pt-msg".into()],
        }
    );

    // Person says "not good" (`opens_new_point == true`) with tick set: tick settles nothing.
    let not_good = CardAnswer {
        question_id: "q-1".into(),
        choice: "not_good".into(),
        is_yes: false,
        tick_checked: true,
        words: None,
        answered_by: Answerer::Person,
        opens_new_point: true,
    };
    assert_eq!(
        approvals::validate_and_record_answer(&conn, &card, &not_good, &live, "rework", "t2")
            .unwrap(),
        AnswerOutcome::Accepted {
            next_step: "rework".into(),
            settled_point_ids: vec![],
            unsettled_point_ids: vec!["pt-check".into(), "pt-msg".into()],
        }
    );
}

#[test]
fn one_move_enforces_priority_stop_before_report_and_late_no_begun_border() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("one_move.sqlite");
    let open = || {
        let c = Connection::open(&db_path).unwrap();
        one_move::ensure_tables(&c).unwrap();
        approvals::ensure_tables(&c).unwrap();
        c
    };

    // Priority ordering check.
    let mut batch = vec![
        (EventPriority::Report, "report"),
        (EventPriority::Yes, "yes"),
        (EventPriority::Stop, "stop"),
        (EventPriority::No, "no"),
        (EventPriority::TakenBack, "taken_back"),
        (EventPriority::Result, "result"),
        (EventPriority::MessageOrChangedContent, "msg"),
    ];
    one_move::sort_by_priority(&mut batch);
    let ordered: Vec<&str> = batch.into_iter().map(|(_, s)| s).collect();
    assert_eq!(
        ordered,
        vec!["stop", "taken_back", "no", "msg", "yes", "result", "report"]
    );

    // Test 5: "stop, then closed, before saved report" -> after reopen, sends `end` never report,
    // and a subsequent `save_pending_report` cannot overwrite the persisted stop.
    {
        let mut conn = open();
        one_move::save_pending_report(&mut conn, "run-stop", "{\"result\":\"ready\"}", "t1")
            .unwrap();
        one_move::record_person_stop(&mut conn, "run-stop", "t2").unwrap();
        one_move::save_pending_report(&mut conn, "run-stop", "{\"result\":\"late\"}", "t2b")
            .unwrap();
    }
    {
        let conn = open();
        let st = one_move::load_state(&conn, "run-stop").unwrap();
        assert_eq!(one_move::next_outbound_action(&st), OutboundAction::SendEnd);
        assert_eq!(st.pending_report, None);
    }

    // Test 7: stop before `start` answered -> `unknown_run` records `needs_where_recheck`.
    {
        let mut conn = open();
        one_move::record_stop_unknown_run(&mut conn, "run-early", "t3").unwrap();
    }
    {
        let conn = open();
        let st = one_move::load_state(&conn, "run-early").unwrap();
        assert!(st.stopped_by_person && st.needs_where_recheck);
    }

    // Late no before `begun` reverts, takes back unsent report, and deletes the saved yes answer.
    {
        let mut conn = open();
        let card = ShownCard {
            question_id: "q-late-1".into(),
            run_id: "run-late-1".into(),
            step_id: "review".into(),
            shown_version: 1,
            shown_digest: "d1".into(),
            work_showable: true,
            open_points: vec![],
            is_points_card: false,
            tick_default: false,
        };
        let live = LiveWorkSnapshot {
            version: 1,
            digest: "d1".into(),
            open_points: vec![],
        };
        let yes = CardAnswer {
            question_id: "q-late-1".into(),
            choice: "accept".into(),
            is_yes: true,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        };
        approvals::validate_and_record_answer(&conn, &card, &yes, &live, "done", "t4a").unwrap();
        one_move::save_pending_report(&mut conn, "run-late-1", "{\"result\":\"ok\"}", "t4")
            .unwrap();
        assert_eq!(
            one_move::apply_late_no(&mut conn, "run-late-1", Some("q-late-1"), "t5").unwrap(),
            LateNoOutcome::RevertedToQuestionWithNo
        );
        let st = one_move::load_state(&conn, "run-late-1").unwrap();
        assert_eq!(st.pending_report, None);
        let saved_yes_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_answers WHERE run_id = 'run-late-1' AND question_id = 'q-late-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(saved_yes_count, 0);

        // Any onward answer stored under the question key (even non-yes) is cleared by `apply_late_no`.
        let non_yes_card = ShownCard {
            question_id: "q-non-yes".into(),
            ..card
        };
        let non_yes = CardAnswer {
            question_id: "q-non-yes".into(),
            choice: "reject".into(),
            is_yes: false,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        };
        approvals::validate_and_record_answer(&conn, &non_yes_card, &non_yes, &live, "stop", "t5b")
            .unwrap();
        assert_eq!(
            one_move::apply_late_no(&mut conn, "run-late-1", Some("q-non-yes"), "t5c").unwrap(),
            LateNoOutcome::RevertedToQuestionWithNo
        );
        let non_yes_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocks_v1_answers WHERE run_id = 'run-late-1' AND question_id = 'q-non-yes'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(non_yes_count, 0);
    }

    // Concurrent stop and pending-report writes serialize via `global_run_locks` + immediate tx.
    {
        let p1 = db_path.clone();
        let p2 = db_path.clone();
        let t1 = std::thread::spawn(move || {
            let mut c = Connection::open(&p1).unwrap();
            c.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            one_move::record_person_stop(&mut c, "run-race", "t-race-1").unwrap();
        });
        let t2 = std::thread::spawn(move || {
            let mut c = Connection::open(&p2).unwrap();
            c.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            one_move::save_pending_report(&mut c, "run-race", "{\"result\":\"ok\"}", "t-race-2")
                .unwrap();
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let conn = open();
        let st = one_move::load_state(&conn, "run-race").unwrap();
        assert_eq!(one_move::next_outbound_action(&st), OutboundAction::SendEnd);
        assert_eq!(st.pending_report, None);
    }

    // Late no after `begun` persists `late_no_hold` across restart and holds outbound report;
    // clear refusal without "Stop it" clears `late_no_hold` and takes back the report;
    // pressing "Stop it" keeps `stopped` even if server later clearly refuses the report.
    {
        let mut conn = open();
        let mut st = one_move::load_state(&conn, "run-late-clear").unwrap();
        st.pending_report = Some("{\"result\":\"done\"}".into());
        st.report_in_flight = true;
        st.begun = BegunState::ReportMayHaveGoneOut {
            block_id: "b1".into(),
        };
        one_move::save_state(&conn, &st, "t6a").unwrap();
        assert!(matches!(
            one_move::apply_late_no(&mut conn, "run-late-clear", None, "t6b").unwrap(),
            LateNoOutcome::HeldForPersonDecision { .. }
        ));
        let reverted =
            one_move::on_report_clearly_refused(&mut conn, "run-late-clear", "t6c").unwrap();
        // S2, S3 & R5: `late_no_hold` stays true until the person answers the open late-no card,
        // `begun` returns to `NotBegun`, and `pending_report` stays saved beside the hold so
        // "Let it finish" can still resend it (while `next_outbound_action` holds for the card).
        assert!(reverted.late_no_hold);
        assert_eq!(
            reverted.pending_report.as_deref(),
            Some("{\"result\":\"done\"}")
        );
        assert_eq!(
            one_move::next_outbound_action(&reverted),
            OutboundAction::HoldForLateNoCard
        );
        assert_eq!(reverted.begun, BegunState::NotBegun);
    }
    {
        let mut conn = open();
        let mut st = one_move::load_state(&conn, "run-late-2").unwrap();
        st.pending_report = Some("{\"result\":\"done\"}".into());
        st.report_in_flight = true;
        st.begun = BegunState::ReportMayHaveGoneOut {
            block_id: "b1".into(),
        };
        one_move::save_state(&conn, &st, "t6").unwrap();

        assert!(matches!(
            one_move::apply_late_no(&mut conn, "run-late-2", None, "t7").unwrap(),
            LateNoOutcome::HeldForPersonDecision { .. }
        ));
    }
    {
        let mut conn = open();
        let st = one_move::load_state(&conn, "run-late-2").unwrap();
        assert_eq!(
            one_move::next_outbound_action(&st),
            OutboundAction::HoldForLateNoCard
        );
        one_move::record_late_no_stop_it(&mut conn, "run-late-2", r#"{"result":"stopped"}"#, "t8")
            .unwrap();
        let after_refusal =
            one_move::on_report_clearly_refused(&mut conn, "run-late-2", "t9").unwrap();
        assert_eq!(
            after_refusal.pending_report.as_deref(),
            Some(r#"{"result":"stopped","state":{}}"#)
        );
    }

    // Message during in-flight report becomes draft when run ended.
    {
        let mut conn = open();
        one_move::record_message_during_report(&mut conn, "run-msg", "also check X", "t10")
            .unwrap();
        let st = one_move::resolve_message_after_report(&mut conn, "run-msg", true, "t11").unwrap();
        assert_eq!(st.pending_message, None);
        assert_eq!(st.draft_message.as_deref(), Some("also check X"));
    }
}

#[test]
fn a_no_holds_across_runs_versions_work_kinds_and_consumes_single_yes_once() {
    let conn = Connection::open_in_memory().unwrap();
    refusals::ensure_tables(&conn).unwrap();

    // Action refusal holds on checkout across runs and voids unused yes.
    refusals::grant_single_start_yes(&conn, "run-1", "git.push", "t1").unwrap();
    refusals::record_no_to_action(&conn, "co-1", "run-1", "git.push", "No push", "t2").unwrap();
    assert!(!refusals::consume_single_start_yes(&conn, "run-1", "git.push").unwrap());
    assert!(refusals::is_action_refused(&conn, "co-1", "run-1", "git.push").unwrap());
    assert!(refusals::is_action_refused(&conn, "co-1", "run-2", "git.push").unwrap());
    assert!(!refusals::is_action_refused(&conn, "co-2", "run-2", "git.push").unwrap());

    // Text refusal holds until person explicitly accepts.
    refusals::record_no_to_text(&conn, "run-1", "design-doc", "No to design", "t3").unwrap();
    assert!(refusals::is_text_refused(&conn, "run-1", "design-doc").unwrap());
    refusals::clear_text_refusal_by_person_yes(&conn, "run-1", "design-doc").unwrap();
    assert!(!refusals::is_text_refused(&conn, "run-1", "design-doc").unwrap());

    // AI start refusal: "Decide this by my settings again" clears ONLY that work kind.
    refusals::record_no_to_ai_start(&conn, "run-1", "write", "No writing", "t4").unwrap();
    refusals::record_no_to_ai_start(&conn, "run-1", "review", "No review", "t5").unwrap();
    refusals::restore_settings_for_work_kind(&conn, "run-1", "write").unwrap();
    assert!(!refusals::ai_start_requires_person(&conn, "run-1", "write").unwrap());
    assert!(refusals::ai_start_requires_person(&conn, "run-1", "review").unwrap());

    // Single-start yes counts for ONE start only.
    refusals::grant_single_start_yes(&conn, "run-1", "write", "t6").unwrap();
    assert!(refusals::consume_single_start_yes(&conn, "run-1", "write").unwrap());
    assert!(!refusals::consume_single_start_yes(&conn, "run-1", "write").unwrap());

    // Run refusal listing for safety-floor brief injection.
    let list = refusals::list_run_refusals(&conn, "run-1").unwrap();
    assert_eq!(list, vec!["No push", "No review"]);
}
