//! Integration tests for `blocks.v1` piece 1, PR 4:
//! - Guarantee 12 (`what-the-orchestrator-gets`)
//! - Guarantee 13 (`step-broke-off` & `what-a-step-gets`, tests 10, 11, 15, 19, 21, 22, 24, 25, 33)
//! - Guarantee 14 (`after-a-restart`, tests 8, 9, 17, 20, 26, 27, 32)
//! - Outside-observer harness + 5 planted fault tests
//! - Server capabilities gating & rollback handling (with `SUPPORTED_BLOCKS_V1_PIECE == 0`)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::{params, Connection};
use serde_json::json;

use tamma_workflows::blocks_v1::approvals::{Answerer, OpenPointKind};
use tamma_workflows::blocks_v1::choice_with_words::WordsRequirement;
use tamma_workflows::blocks_v1::observer::{self, ObservedEvent, ObserverViolation};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint, WorkItem};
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
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

fn setup_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    one_move::ensure_tables(&conn).unwrap();
    refusals::ensure_tables(&conn).unwrap();
    open_points::ensure_tables(&conn).unwrap();
    pre_start::ensure_tables(&conn).unwrap();
    open_wish::ensure_tables(&conn).unwrap();
    orchestrator_boundary::ensure_tables(&conn).unwrap();
    step_progress::ensure_tables(&conn).unwrap();
    restart_recovery::ensure_tables(&conn).unwrap();
    conn
}

#[test]
fn orchestrator_boundary_receives_status_line_respects_handover_and_last_look() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let mut conn = setup_conn();

    // Build scrubbed Orchestrator input: receives unfolded status line and only `has_open_message`
    // boolean (never the message text), with private values scrubbed.
    let inp = orchestrator_boundary::build_orchestrator_input(
        &conn,
        "run-orc",
        "q-1",
        "Ship using secret-key-123?",
        true,
        &["secret-key-123".into()],
    )
    .unwrap();
    assert_eq!(inp.status_line, "Nothing is open");
    assert!(inp.has_open_message);
    assert!(!inp.question_text.contains("secret-key-123"));
    assert!(inp.question_text.contains("[REDACTED]"));

    // Open message waiting -> hands over and records handover lock.
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "q-1",
            "doc",
            "yes",
            true,
            WordsRequirement::None,
            true,
            false,
            "t1",
        )
        .unwrap(),
        OrchestratorDecisionOutcome::HandoverToPerson {
            reason: "person message is waiting",
        }
    );
    assert!(orchestrator_boundary::is_handed_over(&conn, "run-orc").unwrap());

    // Even after message is gone, handover keeps Orchestrator out until person answers a card.
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "q-1",
            "doc",
            "yes",
            true,
            WordsRequirement::None,
            false,
            false,
            "t2",
        )
        .unwrap(),
        OrchestratorDecisionOutcome::HandoverToPerson {
            reason: "run is handed over to the person",
        }
    );

    // Person answers question -> handover lifted.
    orchestrator_boundary::clear_handover_on_person_answer(
        &mut conn,
        "run-orc",
        PersonCardKind::Question,
    )
    .unwrap();
    assert!(!orchestrator_boundary::is_handed_over(&conn, "run-orc").unwrap());

    // Choice with words -> Orchestrator hands over.
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "q-1",
            "doc",
            "revise",
            false,
            WordsRequirement::MustBeFilled,
            false,
            false,
            "t3",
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

    // Open point blocks Orchestrator choice that `means` accept.
    open_points::save_step_work_and_points(
        &mut conn,
        "run-orc",
        &WorkItem {
            run_id: "run-orc".into(),
            item_key: "doc".into(),
            label: "Doc".into(),
            current_version: 1,
            content_sha256: "d1".into(),
            showable: true,
        },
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
        "t4",
    )
    .unwrap();
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "q-1",
            "doc",
            "yes",
            true,
            WordsRequirement::None,
            false,
            false,
            "t5",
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
    one_move::record_person_stop(&mut conn, "run-orc", "t6").unwrap();
    assert_eq!(
        orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "run-orc",
            "q-1",
            "doc",
            "continue",
            false,
            WordsRequirement::None,
            false,
            false,
            "t7",
        )
        .unwrap(),
        OrchestratorDecisionOutcome::DiscardedRace {
            reason: "stop button was pressed while orchestrator was thinking",
        }
    );
}

#[test]
fn step_progress_counts_only_new_content_resets_orc_help_on_person_words_and_assembles_brief() {
    let mut conn = setup_conn();

    // Test 10: only new content is progress across restarts.
    assert_eq!(
        step_progress::record_step_try(&mut conn, "run-sp", "write", Some("sha-1"), 3, "t1")
            .unwrap(),
        TryAttemptOutcome::ProgressRecorded { try_count: 1 }
    );
    // Identical digest -> no progress, increments try count.
    assert_eq!(
        step_progress::record_step_try(&mut conn, "run-sp", "write", Some("sha-1"), 3, "t2")
            .unwrap(),
        TryAttemptOutcome::NoProgress {
            try_count: 2,
            cap_reached: false,
        }
    );
    // Test 11: unusable/empty output -> no progress, reaches cap at 3.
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

    // Tests 22 & 25: Orchestrator help allowed once, then refused without progress; reset ONLY
    // for the first step reached after person words.
    assert!(step_progress::try_use_orchestrator_help(
        &mut conn,
        "run-sp",
        "write",
        Some("sha-2"),
        3,
        "t5"
    )
    .unwrap());
    assert!(!step_progress::try_use_orchestrator_help(
        &mut conn,
        "run-sp",
        "write",
        Some("sha-2"),
        3,
        "t6"
    )
    .unwrap());
    step_progress::reset_orc_help_for_first_step(&mut conn, "run-sp", "write", "t7").unwrap();
    assert!(step_progress::try_use_orchestrator_help(
        &mut conn,
        "run-sp",
        "write",
        Some("sha-2"),
        3,
        "t8"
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

    // Tests 15, 19, 24, 33: record notes oldest-first (with late-no withdrawal mark), missing
    // `reads` step rendered as "not made", wishes included, program output capped with notice,
    // and non-output parts never silently truncated.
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
    let pos1 = text.find("first note").unwrap();
    let pos2 = text.find("second note").unwrap();
    assert!(pos1 < pos2, "record notes must be oldest first");
    assert!(text.contains("withdrawn by late no"));
    assert!(text.contains("[read missing_step] not made"));
    assert!(text.contains("[previous blocked reply]"));
    assert!(text.contains("[person words] please retry with care"));
    assert!(text.contains("150 bytes omitted"));

    // Exceeding total budget fails closed with `TooLongForAi` instead of silently truncating.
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
fn restart_recovery_and_server_capability_gating_hold_all_invariants() {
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
    let unreadable_body = restart_recovery::build_active_runs_body(
        Some("dev-1"),
        None,
        None,
        ServerCapabilitiesState::Unreadable,
        "comp-1",
    );
    assert_eq!(unreadable_body, json!({"device_id": "dev-1"}));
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
            &conn,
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
            &conn,
            "run-rr",
            ServerCapabilitiesState::KnownWithBlocksV1,
            false,
            true,
        )
        .unwrap(),
        RestartDecision::AskWhereFirst
    );

    // Test 26 & 32: HTTP 426 kept report waits while late-no card is open, then is claimed ONCE.
    restart_recovery::keep_report_after_426(&mut conn, "run-rr", r#"{"status":"done"}"#, "t2")
        .unwrap();
    let mut st = one_move::load_state(&conn, "run-rr").unwrap();
    st.late_no_hold = true;
    one_move::save_state(&conn, &st, "t3").unwrap();
    assert_eq!(
        restart_recovery::decide_after_restart(
            &conn,
            "run-rr",
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
        )
        .unwrap(),
        RestartDecision::WaitForLateNoCard
    );
    assert_eq!(
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", "t4").unwrap(),
        None
    );
    st.late_no_hold = false;
    one_move::save_state(&conn, &st, "t5").unwrap();
    assert_eq!(
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", "t6").unwrap(),
        Some(r#"{"status":"done"}"#.to_owned())
    );
    // Second claim returns None (never reported twice).
    assert_eq!(
        restart_recovery::claim_kept_report_once(&mut conn, "run-rr", "t7").unwrap(),
        None
    );

    // Server rollback while run is open -> "can't be asked at the moment" (neither ended nor
    // missing), then resumes cleanly when server advertises `blocks_v1` again.
    let rolled_back = restart_recovery::handle_server_capability_change(
        &mut conn,
        "run-rr",
        ServerCapabilitiesState::KnownWithoutBlocksV1,
        "t8",
    )
    .unwrap()
    .unwrap();
    assert_eq!(rolled_back, LocalRunState::CannotAskNow);
    assert_eq!(rolled_back.display_status(), "can't be asked at the moment");
    assert_eq!(
        restart_recovery::decide_after_restart(
            &conn,
            "run-rr",
            ServerCapabilitiesState::KnownWithoutBlocksV1,
            true,
            true,
        )
        .unwrap(),
        RestartDecision::CannotAskNow
    );
    let resumed = restart_recovery::handle_server_capability_change(
        &mut conn,
        "run-rr",
        ServerCapabilitiesState::KnownWithBlocksV1,
        "t9",
    )
    .unwrap()
    .unwrap();
    assert_eq!(resumed, LocalRunState::Open);

    // Test 20: `unknown_run` keeps local state as-is and NEVER marks it ended.
    assert_eq!(
        restart_recovery::handle_unknown_run(&conn, "run-rr").unwrap(),
        UnknownRunHandling::KeepLocalAsIs
    );
    assert_eq!(
        restart_recovery::get_local_run_state(&conn, "run-rr").unwrap(),
        Some(LocalRunState::Open)
    );

    // Test 27: missing `runs` or `blocks_v1_runs` field returns None (never "none open").
    assert_eq!(
        restart_recovery::parse_open_runs_list(&json!({}), "runs"),
        None
    );
    assert_eq!(
        restart_recovery::parse_open_runs_list(&json!({"runs": []}), "blocks_v1_runs"),
        None
    );
    assert_eq!(
        restart_recovery::parse_open_runs_list(&json!({"runs": [{"run_id": "r1"}]}), "runs"),
        Some(vec!["r1".to_owned()])
    );
}

#[test]
fn outside_observer_catches_all_five_planted_faults() {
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

    // Planted Fault 1: question answered without showing a card.
    let f1 = vec![ObservedEvent::QuestionAnswered {
        question_id: "q-no-card".into(),
        answered_by: Answerer::Person,
        person_pressed_no: false,
        recorded_as_yes: true,
        question_was_locked: false,
        card_required: true,
    }];
    assert_eq!(
        observer::audit_transcript(&f1, &secrets),
        vec![ObserverViolation::QuestionAnsweredWithoutCard {
            question_id: "q-no-card".into(),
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

    // Planted Fault 4: open point left off card.
    let f4 = vec![
        ObservedEvent::CardShown {
            card_id: "c4".into(),
            question_id: Some("q-4".into()),
            shown_open_point_ids: vec![],
        },
        ObservedEvent::OpenPointActiveAtCard {
            card_id: "c4".into(),
            point_id: "pt-hidden".into(),
        },
    ];
    assert_eq!(
        observer::audit_transcript(&f4, &secrets),
        vec![ObserverViolation::OpenPointLeftOffCard {
            card_id: "c4".into(),
            point_id: "pt-hidden".into(),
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
