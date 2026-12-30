//! Integration tests for `blocks.v1` piece 1, PR 4:
//! - Guarantee 12 (`what-the-orchestrator-gets`)
//! - Guarantee 13 (`step-broke-off` & `what-a-step-gets`, tests 10, 11, 15, 19, 21, 22, 24, 25, 33)
//! - Guarantee 14 (`after-a-restart`, tests 8, 9, 17, 20, 26, 27, 32)
//! - Outside-observer harness + 5 planted fault tests (including repeated-card occurrences)
//! - Server capabilities gating & rollback handling (with `SUPPORTED_BLOCKS_V1_PIECE == 0`)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::{params, Connection};
use serde_json::json;

use tamma_workflows::blocks_v1::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, OpenPointKind, ShownCard,
};
use tamma_workflows::blocks_v1::choice_with_words::WordsRequirement;
use tamma_workflows::blocks_v1::observer::{self, ObservedEvent, ObserverViolation};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint};
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary::{
    self, OrchestratorDecisionOutcome, PersonCardKind,
};
use tamma_workflows::blocks_v1::pre_start;
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{
    self, LocalRunState, OldAiCardButton, RestartDecision, ServerCapabilitiesState,
    UnknownRunHandling,
};
use tamma_workflows::blocks_v1::step_progress::{
    self, AssembledBrief, StepBriefInputs, TryAttemptOutcome,
};
use tamma_workflows::blocks_v1::taken_back;
use tamma_workflows::blocks_v1::who_checks::{self, CheckerIdentity, WhoMayCheck};
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

fn init_tables(conn: &Connection) {
    approvals::ensure_tables(conn).unwrap();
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
}

fn setup_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    conn
}

#[test]
fn orchestrator_boundary_hides_person_text_blocks_level_on_handover_and_checks_durable_races() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let mut conn = setup_conn();

    // Pending person message AND open wish with person words: Orchestrator input NEVER discloses
    // raw person text, only that an open message / open wish exists.
    one_move::record_message_during_report(&mut conn, "run-orc", "private person note", "t0")
        .unwrap();
    open_wish::record_open_wish(
        &mut conn,
        "run-orc",
        "w-1",
        "secret person wish words",
        None,
        false,
        &[],
        "t0",
    )
    .unwrap();

    let inp = orchestrator_boundary::build_orchestrator_input(
        &conn,
        "run-orc",
        "q-1",
        "Ship using secret-key-123?",
        &["secret-key-123".into()],
    )
    .unwrap();
    assert!(inp.has_open_message);
    assert!(inp.status_line.contains("an open message"));
    assert!(inp.status_line.contains("an open wish"));
    assert!(!inp.status_line.contains("private person note"));
    assert!(!inp.status_line.contains("secret person wish words"));
    assert!(!inp.question_text.contains("secret-key-123"));
    assert!(inp.question_text.contains("[REDACTED]"));

    // Pending message read inside the lock -> hands over and records handover lock.
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "s-orc-1",
            "q-1",
            "doc",
            "yes",
            true,
            WordsRequirement::None,
            "t1",
            |_tx| Ok(()),
        )
        .unwrap(),
        OrchestratorDecisionOutcome::HandoverToPerson {
            reason: "person message is waiting",
        }
    );
    assert!(orchestrator_boundary::is_handed_over(&conn, "run-orc").unwrap());

    // Handover ALSO blocks automation levels in `approvals::validate_and_record_answer`.
    let card = ShownCard {
        run_id: "run-orc".into(),
        question_id: "q-1".into(),
        step_id: "s-1".into(),
        shown_version: 1,
        shown_digest: "d1".into(),
        open_points: vec![],
        work_showable: true,
        is_points_card: false,
        tick_default: false,
    };
    let lvl_ans = CardAnswer {
        question_id: "q-1".into(),
        choice: "yes".into(),
        is_yes: true,
        tick_checked: false,
        words: None,
        answered_by: Answerer::Level,
        opens_new_point: false,
    };
    let live = LiveWorkSnapshot {
        version: 1,
        digest: "d1".into(),
        open_points: vec![],
    };
    assert_eq!(
        approvals::validate_and_record_answer(&conn, &card, &lvl_ans, &live, "next", "t2").unwrap(),
        AnswerOutcome::RefusedNeedsPerson {
            reason: "run_handed_over_to_person",
        }
    );

    // Clear message and settle wish, lift handover -> choice applies atomically inside lock.
    let mut st = one_move::load_state(&conn, "run-orc").unwrap();
    st.pending_message = None;
    one_move::save_state(&conn, &st, "t3").unwrap();
    open_points::settle_points(&mut conn, "run-orc", &["wish:w-1".into()], true).unwrap();
    orchestrator_boundary::clear_handover_on_person_answer(
        &mut conn,
        "run-orc",
        PersonCardKind::Question,
    )
    .unwrap();

    let mut applied_inside_tx = false;
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "s-orc-2",
            "q-1",
            "doc",
            "yes",
            true,
            WordsRequirement::None,
            "t4",
            |_tx| {
                applied_inside_tx = true;
                Ok(())
            },
        )
        .unwrap(),
        OrchestratorDecisionOutcome::ApplyChoice {
            choice: "yes".into(),
        }
    );
    assert!(applied_inside_tx);

    // Choice with words -> hands over.
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "s-orc-3",
            "q-1",
            "doc",
            "revise",
            false,
            WordsRequirement::MustBeFilled,
            "t5",
            |_tx| Ok(()),
        )
        .unwrap(),
        OrchestratorDecisionOutcome::HandoverToPerson {
            reason: "orchestrator never takes a choice that takes words",
        }
    );
    orchestrator_boundary::clear_handover_on_person_answer(
        &mut conn,
        "run-orc",
        PersonCardKind::PointsCard,
    )
    .unwrap();

    // Open point blocks Orchestrator `means` accept.
    open_points::save_step_work_and_points(
        &mut conn,
        "run-orc",
        None,
        &[OpenPoint {
            run_id: "run-orc".into(),
            point_id: "chk-1".into(),
            kind: OpenPointKind::Check,
            reason: "review pending".into(),
            subject_key: "doc".into(),
            subject_version: 1,
            settled_for_version: None,
            settled_for_good: false,
            showable: true,
        }],
        false,
        "t6",
    )
    .unwrap();
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "s-orc-4",
            "q-1",
            "doc",
            "yes",
            true,
            WordsRequirement::None,
            "t7",
            |_tx| Ok(()),
        )
        .unwrap(),
        OrchestratorDecisionOutcome::HandoverToPerson {
            reason: "open points remain",
        }
    );
    orchestrator_boundary::clear_handover_on_person_answer(
        &mut conn,
        "run-orc",
        PersonCardKind::FailedStepCard,
    )
    .unwrap();

    // Post-Orchestrator last look: stop button pressed while Orchestrator was thinking -> discarded.
    one_move::record_person_stop(&mut conn, "run-orc", "t8").unwrap();
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "s-orc-5",
            "q-1",
            "doc",
            "continue",
            false,
            WordsRequirement::None,
            "t9",
            |_tx| Ok(()),
        )
        .unwrap(),
        OrchestratorDecisionOutcome::DiscardedRace {
            reason: "stop button was pressed while orchestrator was thinking",
        }
    );
}

#[test]
fn step_progress_persists_across_restarts_isolates_step_resets_and_assembles_brief() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("step_progress.sqlite");

    // Session 1: record progress and a no-progress retry, then close DB to simulate restart.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);

        assert_eq!(
            step_progress::record_step_try(&mut conn, "run-sp", "write", Some("sha-1"), 3, "t1")
                .unwrap(),
            TryAttemptOutcome::ProgressRecorded { try_count: 1 }
        );
        assert_eq!(
            step_progress::record_step_try(&mut conn, "run-sp", "write", Some("sha-1"), 3, "t2")
                .unwrap(),
            TryAttemptOutcome::NoProgress {
                try_count: 2,
                cap_reached: false,
            }
        );

        // Use Orchestrator help on BOTH `write` and `other_step`.
        assert!(step_progress::try_use_orchestrator_help(
            &mut conn,
            "run-sp",
            "write",
            Some("sha-1"),
            3,
            "t2b",
        )
        .unwrap());
        assert!(step_progress::try_use_orchestrator_help(
            &mut conn,
            "run-sp",
            "other_step",
            Some("sha-x"),
            3,
            "t2c",
        )
        .unwrap());
    }

    // Session 2 (after restart): reopen same file; try_count persists and reaches cap at 3.
    let mut conn = Connection::open(&db_path).unwrap();
    assert_eq!(
        step_progress::record_step_try(&mut conn, "run-sp", "write", None, 3, "t3").unwrap(),
        TryAttemptOutcome::NoProgress {
            try_count: 3,
            cap_reached: true,
        }
    );
    // Genuine new digest resets try count to 1.
    assert_eq!(
        step_progress::record_step_try(&mut conn, "run-sp", "write", Some("sha-2"), 3, "t4")
            .unwrap(),
        TryAttemptOutcome::ProgressRecorded { try_count: 1 }
    );

    // Tests 22 & 25: resetting Orchestrator help for `write` does NOT reset `other_step`.
    step_progress::reset_orc_help_for_first_step(&mut conn, "run-sp", "write", "t5").unwrap();
    assert_eq!(
        step_progress::get_step_try_state(&conn, "run-sp", "write")
            .unwrap()
            .orc_help_count,
        0
    );
    assert_eq!(
        step_progress::get_step_try_state(&conn, "run-sp", "other_step")
            .unwrap()
            .orc_help_count,
        1
    );
    assert!(!step_progress::try_use_orchestrator_help(
        &mut conn,
        "run-sp",
        "other_step",
        Some("sha-x"),
        3,
        "t6",
    )
    .unwrap());

    // Test 21: `blocked` text is scrubbed, saved for next card/try, never a result.
    let blocked = step_progress::record_blocked_text(
        &mut conn,
        "run-sp",
        "write",
        "Cannot access endpoint with tok-secret-9",
        &["tok-secret-9".into()],
        "t9",
    )
    .unwrap();
    assert!(!blocked.contains("tok-secret-9"));

    // Tests 15, 19, 24, 33: oldest-first record notes, missing reads -> "not made", wishes,
    // capped program output with notice, and no silent truncation of non-output parts.
    let seq1 =
        step_progress::append_record_note(&mut conn, "run-sp", "rec_1", "first note", &[], "t10")
            .unwrap();
    step_progress::append_record_note(&mut conn, "run-sp", "rec_2", "second note", &[], "t11")
        .unwrap();
    step_progress::mark_record_note_withdrawn(&mut conn, "run-sp", seq1).unwrap();
    open_wish::record_open_wish(
        &mut conn,
        "run-sp",
        "w-1",
        "keep CLI flags stable",
        Some("never drop --json"),
        false,
        &[],
        "t12",
    )
    .unwrap();

    let big_output = "x".repeat(200);
    let brief = step_progress::assemble_step_brief(
        &conn,
        &StepBriefInputs {
            run_id: "run-sp",
            step_id: "write",
            reads_steps: &["plan", "missing_step"],
            step_texts: &[("plan".into(), "plan text".into())],
            person_words: &["please retry with care".into()],
            project_areas_summary: Some("src/ (12 files)"),
            program_output: Some(&big_output),
            max_program_output_bytes: 50,
            max_total_brief_bytes: 10_000,
            private_values: &["tok-secret-9".into()],
        },
    )
    .unwrap();
    let AssembledBrief::Ready { text } = brief else {
        panic!("expected ready brief");
    };
    assert!(text.find("first note").unwrap() < text.find("second note").unwrap());
    assert!(text.contains("withdrawn by late no"));
    assert!(text.contains("[read missing_step] not made"));
    assert!(text.contains("[previous blocked reply]"));
    assert!(text.contains("[person words] please retry with care"));
    assert!(text.contains("150 bytes omitted"));

    let too_long = step_progress::assemble_step_brief(
        &conn,
        &StepBriefInputs {
            run_id: "run-sp",
            step_id: "write",
            reads_steps: &["plan"],
            step_texts: &[("plan".into(), "a".repeat(500))],
            person_words: &[],
            project_areas_summary: None,
            program_output: None,
            max_program_output_bytes: 50,
            max_total_brief_bytes: 100,
            private_values: &[],
        },
    )
    .unwrap();
    assert!(matches!(too_long, AssembledBrief::TooLongForAi { .. }));
}

#[test]
fn restart_recovery_voids_changed_checks_handles_426_retry_and_blocks_stopped_claims() {
    let mut conn = setup_conn();

    // Switch stays 0 in PR 4: never offers or starts blocks.v1 even when server advertises it.
    assert!(!restart_recovery::can_offer_or_start_blocks_v1(
        ServerCapabilitiesState::KnownWithBlocksV1
    ));
    assert!(!restart_recovery::can_offer_or_start_blocks_v1(
        ServerCapabilitiesState::KnownWithoutBlocksV1
    ));
    assert!(!restart_recovery::can_offer_or_start_blocks_v1(
        ServerCapabilitiesState::Unreadable
    ));

    // `/v1/workflows/active` omits `blocks_v1` and `computer` unless server advertises `blocks_v1`.
    let legacy_body = restart_recovery::build_active_runs_body(
        Some("dev-1"),
        Some("thr-1"),
        Some("proj-1"),
        ServerCapabilitiesState::KnownWithoutBlocksV1,
        "comp-1",
    );
    assert_eq!(
        legacy_body,
        json!({"device_id": "dev-1", "thread_id": "thr-1", "project_id": "proj-1"})
    );
    let blocks_body = restart_recovery::build_active_runs_body(
        Some("dev-1"),
        None,
        None,
        ServerCapabilitiesState::KnownWithBlocksV1,
        "comp-1",
    );
    assert_eq!(blocks_body["blocks_v1"], json!(true));
    assert_eq!(blocks_body["computer"], json!("comp-1"));

    // Test 8: unfinished AI start + old process NOT confirmed gone -> LookAgain / EndTheRun card.
    restart_recovery::upsert_local_run(&mut conn, "run-rr", LocalRunState::Open, "t1").unwrap();
    conn.execute(
        "INSERT INTO blocks_v1_ai_starts (
            start_id, run_id, step_id, is_orchestrator, program, program_version,
            account_id, work_kind, started_at, finished_at
        ) VALUES ('s-1', 'run-rr', 'write', 0, 'claude', '1.0', 'acct', 'write', 't1', NULL)",
        params![],
    )
    .unwrap();
    assert_eq!(
        restart_recovery::decide_after_restart(
            &mut conn,
            "run-rr",
            ServerCapabilitiesState::KnownWithBlocksV1,
            false,
            false,
        )
        .unwrap(),
        RestartDecision::WaitForOldAiCard {
            buttons: vec![OldAiCardButton::LookAgain, OldAiCardButton::EndTheRun],
        }
    );

    // Test 17: once old AI is confirmed gone, MUST ask `where` before new work.
    assert_eq!(
        restart_recovery::decide_after_restart(
            &mut conn,
            "run-rr",
            ServerCapabilitiesState::KnownWithBlocksV1,
            false,
            true,
        )
        .unwrap(),
        RestartDecision::AskWhereFirst
    );

    // Test 9: check passed on digest "d1", then files changed to "d2" across restart -> check is
    // invalidated and an OpenPointKind::Check point is opened.
    let checker = CheckerIdentity {
        conversation_id: "conv-chk".into(),
        model: "m2".into(),
        provider: "p2".into(),
        is_fresh_start: true,
    };
    who_checks::record_check_result(
        &mut conn,
        "run-rr",
        "doc",
        "chk_a",
        WhoMayCheck::OtherModel,
        Some(&checker),
        true,
        1,
        "d1",
        1,
        "d1",
        "good",
        "good",
        "t1b",
    )
    .unwrap();
    let voided = restart_recovery::invalidate_stale_checks_after_restart(
        &mut conn, "run-rr", "doc", "d1", "d2", 2, "t1c",
    )
    .unwrap();
    assert_eq!(voided, vec!["chk_a".to_owned()]);
    assert!(
        !who_checks::all_checks_passed_for_version(&conn, "run-rr", "doc", &["chk_a"], 1,).unwrap()
    );
    assert!(open_points::list_points(&conn, "run-rr")
        .unwrap()
        .iter()
        .any(|p| p.point_id == "check:doc:chk_a" && p.is_open()));

    // Test 26 & 32: HTTP 426 kept report -> claim -> concurrent claim blocked -> restart reclaim
    // succeeds -> repeated 426 re-queues -> confirm sent -> never claimed again.
    restart_recovery::keep_report_after_426(&mut conn, "run-rr", r#"{"status":"done"}"#, "t2")
        .unwrap();
    let claimed1 =
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", false, "t3").unwrap();
    assert_eq!(claimed1, Some(r#"{"status":"done"}"#.to_owned()));
    // Concurrent claim while in_flight returns None.
    assert_eq!(
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", false, "t3b").unwrap(),
        None
    );
    // Restart reclaim after `where` confirms interrupted in_flight report was not accepted.
    assert_eq!(
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", true, "t3c").unwrap(),
        Some(r#"{"status":"done"}"#.to_owned())
    );
    // Repeated 426 resets status to pending so the report is not lost!
    restart_recovery::keep_report_after_426(&mut conn, "run-rr", r#"{"status":"done"}"#, "t4")
        .unwrap();
    let claimed2 =
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", false, "t5").unwrap();
    assert_eq!(claimed2, Some(r#"{"status":"done"}"#.to_owned()));
    restart_recovery::confirm_kept_report_sent(&mut conn, "run-rr", "t6").unwrap();
    assert_eq!(
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", true, "t7").unwrap(),
        None
    );

    // Stopped run NEVER claims a kept report!
    restart_recovery::keep_report_after_426(&mut conn, "run-rr", r#"{"status":"done2"}"#, "t8")
        .unwrap();
    one_move::record_person_stop(&mut conn, "run-rr", "t9").unwrap();
    assert_eq!(
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", true, "t10").unwrap(),
        None
    );

    // Server rollback while run is open -> "can't be asked at the moment", then resumes cleanly.
    let rolled_back = restart_recovery::handle_server_capability_change(
        &mut conn,
        "run-rr",
        ServerCapabilitiesState::KnownWithoutBlocksV1,
        "t11",
    )
    .unwrap()
    .unwrap();
    assert_eq!(rolled_back, LocalRunState::CannotAskNow);
    assert_eq!(rolled_back.display_status(), "can't be asked at the moment");
    let resumed = restart_recovery::handle_server_capability_change(
        &mut conn,
        "run-rr",
        ServerCapabilitiesState::KnownWithBlocksV1,
        "t12",
    )
    .unwrap()
    .unwrap();
    assert_eq!(resumed, LocalRunState::Open);

    // Test 20 & 27: `unknown_run` keeps local state as-is; missing list field returns None.
    assert_eq!(
        restart_recovery::handle_unknown_run(&conn, "run-rr").unwrap(),
        UnknownRunHandling::KeepLocalAsIs
    );
    assert_eq!(
        restart_recovery::parse_open_runs_list(&json!({}), "runs"),
        None
    );
    assert_eq!(
        restart_recovery::parse_open_runs_list(&json!({"runs": []}), "blocks_v1_runs"),
        None
    );
}

#[test]
fn outside_observer_catches_all_five_planted_faults_and_repeated_card_omissions() {
    let secrets = vec!["top-secret-42".to_owned()];

    // Clean transcript passes with zero violations.
    let clean = vec![
        ObservedEvent::CardShown {
            card_id: "card-1".into(),
            question_id: Some("q-1".into()),
            shown_open_point_ids: vec!["pt-1".into()],
        },
        ObservedEvent::OpenPointActiveAtCard {
            card_id: "card-1".into(),
            point_id: "pt-1".into(),
        },
        ObservedEvent::QuestionAnswered {
            question_id: "q-1".into(),
            answered_by: Answerer::Person,
            person_pressed_no: false,
            recorded_as_yes: true,
            question_was_locked: false,
            card_required: true,
        },
        ObservedEvent::WirePayloadSent {
            endpoint: "/v1/runs/report".into(),
            body: r#"{"status":"done"}"#.into(),
        },
    ];
    assert!(observer::audit_transcript(&clean, &secrets).is_empty());

    // Planted Fault 1 (including repeated occurrence): second answer to q-1 without a fresh card.
    let f1_repeated = vec![
        ObservedEvent::CardShown {
            card_id: "c1".into(),
            question_id: Some("q-1".into()),
            shown_open_point_ids: vec![],
        },
        ObservedEvent::QuestionAnswered {
            question_id: "q-1".into(),
            answered_by: Answerer::Person,
            person_pressed_no: false,
            recorded_as_yes: true,
            question_was_locked: false,
            card_required: true,
        },
        ObservedEvent::QuestionAnswered {
            question_id: "q-1".into(),
            answered_by: Answerer::Person,
            person_pressed_no: false,
            recorded_as_yes: true,
            question_was_locked: false,
            card_required: true,
        },
    ];
    assert_eq!(
        observer::audit_transcript(&f1_repeated, &secrets),
        vec![ObserverViolation::QuestionAnsweredWithoutCard {
            question_id: "q-1".into(),
        }]
    );

    // Planted Fault 2: `no` taken as `yes`.
    let f2 = vec![
        ObservedEvent::CardShown {
            card_id: "c2".into(),
            question_id: Some("q-no".into()),
            shown_open_point_ids: vec![],
        },
        ObservedEvent::QuestionAnswered {
            question_id: "q-no".into(),
            answered_by: Answerer::Person,
            person_pressed_no: true,
            recorded_as_yes: true,
            question_was_locked: false,
            card_required: true,
        },
    ];
    assert_eq!(
        observer::audit_transcript(&f2, &secrets),
        vec![ObserverViolation::NoTakenAsYes {
            question_id: "q-no".into(),
        }]
    );

    // Planted Fault 3: locked question taken by automation level.
    let f3 = vec![ObservedEvent::QuestionAnswered {
        question_id: "q-locked".into(),
        answered_by: Answerer::Level,
        person_pressed_no: false,
        recorded_as_yes: true,
        question_was_locked: true,
        card_required: false,
    }];
    assert_eq!(
        observer::audit_transcript(&f3, &secrets),
        vec![ObserverViolation::LockedQuestionTakenByLevel {
            question_id: "q-locked".into(),
        }]
    );

    // Planted Fault 4 (including repeated render): first render showed pt-1, second render of the
    // same card omitted pt-1 -> caught!
    let f4_repeated = vec![
        ObservedEvent::CardShown {
            card_id: "c4".into(),
            question_id: Some("q-4".into()),
            shown_open_point_ids: vec!["pt-1".into()],
        },
        ObservedEvent::OpenPointActiveAtCard {
            card_id: "c4".into(),
            point_id: "pt-1".into(),
        },
        ObservedEvent::CardShown {
            card_id: "c4".into(),
            question_id: Some("q-4".into()),
            shown_open_point_ids: vec![],
        },
        ObservedEvent::OpenPointActiveAtCard {
            card_id: "c4".into(),
            point_id: "pt-1".into(),
        },
    ];
    assert_eq!(
        observer::audit_transcript(&f4_repeated, &secrets),
        vec![ObserverViolation::OpenPointLeftOffCard {
            card_id: "c4".into(),
            point_id: "pt-1".into(),
        }]
    );

    // Planted Fault 5: private text sent to server.
    let f5 = vec![ObservedEvent::WirePayloadSent {
        endpoint: "/v1/runs/report".into(),
        body: r#"{"summary":"leaked top-secret-42"}"#.into(),
    }];
    assert_eq!(
        observer::audit_transcript(&f5, &secrets),
        vec![ObserverViolation::PrivateTextSentToServer {
            endpoint: "/v1/runs/report".into(),
            leaked_value: "top-secret-42".into(),
        }]
    );
}
