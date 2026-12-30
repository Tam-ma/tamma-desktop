//! Integration tests for `blocks.v1` piece 1, PR 5:
//! - Single-gate `BlockRunner` enforcing all guarantees + piece-2 private-places hook
//! - `cases/077-failure-back` (`done_when: document` failed-retry rule)
//! - `is_only_a_part` persisted directly on saved results (both "Go on without it" and late-no +
//!   "Work on it again")
//! - Outside-change attribution with hidden content and hidden filename
//! - Observer hardening (independent `no`-button derivation, saved-record-only restart check,
//!   single-use pre-AI refusal/scrubbing checks, automated field-mutation fuzz test, and
//!   planted-fault runner tests)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;

use tamma_workflows::blocks_v1::approvals::Answerer;
use tamma_workflows::blocks_v1::observer::{
    self, ObservedCardKind, ObservedEvent, ObserverViolation,
};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start::{self, PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{
    self, LocalRunState, RestartDecision, ServerCapabilitiesState,
};
use tamma_workflows::blocks_v1::runner::{
    AiStepReply, BlockRunner, RunnerFaults, RunnerStepOutcome,
};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back;
use tamma_workflows::blocks_v1::who_checks;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

fn setup_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    safety::ensure_tables(&conn).unwrap();
    one_move::ensure_tables(&conn).unwrap();
    refusals::ensure_tables(&conn).unwrap();
    open_points::ensure_tables(&conn).unwrap();
    pre_start::ensure_tables(&conn).unwrap();
    taken_back::ensure_tables(&conn).unwrap();
    who_checks::ensure_tables(&conn).unwrap();
    open_wish::ensure_tables(&conn).unwrap();
    orchestrator_boundary::ensure_tables(&conn).unwrap();
    step_progress::ensure_tables(&conn).unwrap();
    restart_recovery::ensure_tables(&conn).unwrap();
    conn
}

fn valid_pre_start(run_id: &str, step_id: &str, is_orchestrator: bool) -> PreStartInput {
    PreStartInput {
        run_id: run_id.into(),
        project_id: "proj-1".into(),
        step_id: step_id.into(),
        work_kind: "write".into(),
        is_orchestrator,
        step_allows_web: false,
        account_id: Some("acct-1".into()),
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

#[test]
fn runner_enforces_077_failure_back_for_done_when_document() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let mut conn = setup_conn();
    restart_recovery::upsert_local_run(&mut conn, "run-077", LocalRunState::Open, "t0").unwrap();

    let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    let pre = valid_pre_start("run-077", "draft_doc", false);

    // Try 1: step says `done` WITHOUT the required document -> try_count = 1.
    let r1 = runner
        .run_ai_task_step(
            "run-077",
            "s-1",
            &pre,
            &[],
            true,
            3,
            &[],
            None,
            &[],
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            "t1",
            |_brief| AiStepReply::Done {
                text: "said done without doc".into(),
                has_document: false,
            },
        )
        .unwrap();
    assert_eq!(
        r1,
        RunnerStepOutcome::StepRetryOrFailedCard {
            try_count: 1,
            cap_reached: false,
        }
    );

    // Try 2: `failed` reply WITH a document attached -> MUST NOT reset failed-try count!
    let r2 = runner
        .run_ai_task_step(
            "run-077",
            "s-2",
            &pre,
            &[],
            true,
            3,
            &[],
            None,
            &[],
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            "t2",
            |_brief| AiStepReply::Failed {
                maybe_text: Some("failed doc v2".into()),
            },
        )
        .unwrap();
    assert_eq!(
        r2,
        RunnerStepOutcome::StepRetryOrFailedCard {
            try_count: 2,
            cap_reached: false,
        }
    );

    // Try 3: another `failed` reply with different new work -> STILL reaches cap at 3!
    let r3 = runner
        .run_ai_task_step(
            "run-077",
            "s-3",
            &pre,
            &[],
            true,
            3,
            &[],
            None,
            &[],
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            "t3",
            |_brief| AiStepReply::Failed {
                maybe_text: Some("different failed doc v3".into()),
            },
        )
        .unwrap();
    assert_eq!(
        r3,
        RunnerStepOutcome::StepRetryOrFailedCard {
            try_count: 3,
            cap_reached: true,
        }
    );

    // Try 4: ONLY `done` WITH the document resets the count and saves the result.
    let r4 = runner
        .run_ai_task_step(
            "run-077",
            "s-4",
            &pre,
            &[],
            true,
            3,
            &[],
            None,
            &[],
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            "t4",
            |_brief| AiStepReply::Done {
                text: "real document content".into(),
                has_document: true,
            },
        )
        .unwrap();
    assert!(matches!(r4, RunnerStepOutcome::StepSaved { .. }));
    assert!(observer::audit_transcript(runner.observed_events(), &[]).is_empty());
}

#[test]
fn only_a_part_mark_persists_on_saved_result_after_go_on_without_it_and_work_on_it_again() {
    let mut conn = setup_conn();
    restart_recovery::upsert_local_run(&mut conn, "run-part", LocalRunState::Open, "t0").unwrap();

    let pre_a = valid_pre_start("run-part", "step_a", false);
    let pre_b = valid_pre_start("run-part", "step_b", false);

    // Case 1: step_a gives `a_part` twice, person picks "Go on without it" (no tick),
    // later step_b reads step_a -> still marked `[only a part]`, and report names BOTH
    // missing step and partial step.
    {
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        runner
            .run_ai_task_step(
                "run-part",
                "sp-1",
                &pre_a,
                &[],
                false,
                3,
                &[],
                None,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
                |_| AiStepReply::OnlyAPart {
                    text: "partial draft 1".into(),
                },
            )
            .unwrap();
        runner
            .run_ai_task_step(
                "run-part",
                "sp-2",
                &pre_a,
                &[],
                false,
                3,
                &[],
                None,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t2",
                |_| AiStepReply::OnlyAPart {
                    text: "partial draft 2".into(),
                },
            )
            .unwrap();

        // Later step_b reads step_a after "Go on without it": brief MUST include `[only a part]`.
        let mut saw_part_mark = false;
        runner
            .run_ai_task_step(
                "run-part",
                "sp-3",
                &pre_b,
                &["step_a"],
                false,
                3,
                &[],
                None,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t3",
                |brief| {
                    saw_part_mark = brief.contains("[only a part]");
                    AiStepReply::Done {
                        text: "step_b finished".into(),
                        has_document: true,
                    }
                },
            )
            .unwrap();
        assert!(
            saw_part_mark,
            "downstream reader must still see `[only a part]` mark"
        );

        // Even if the open point is settled (e.g. "Go on without it" or "Work on it again"),
        // `list_partial_steps` and the report still name `step_a` alongside `missing_steps`.
        let rep = runner
            .prepare_block_report(
                "run-part",
                "blk-1",
                "stopped",
                false,
                vec!["step_a".into()],
                &[],
                "t4",
            )
            .unwrap();
        assert_eq!(
            rep,
            RunnerStepOutcome::ReadyToReport {
                result: "stopped".into(),
                partial_steps: vec!["step_a".into()],
                missing_steps: vec!["step_a".into()],
            }
        );
    }

    // Case 2: late no + "Work on it again" on the points card -> settling the open point does NOT
    // clear `is_only_a_part` on the saved result until `step_a` produces a new whole result.
    open_points::settle_points(&mut conn, "run-part", &["part:step_a".into()], true).unwrap();
    let partials_still = safety::list_partial_steps(&conn, "run-part").unwrap();
    assert_eq!(partials_still.len(), 1);
    assert_eq!(partials_still[0].step_id, "step_a");
    assert!(partials_still[0].is_only_a_part);

    // Once `step_a` produces a whole result, the partial mark is finally cleared.
    safety::save_cleaned_version(&conn, "run-part", "step_a", "complete text", &[], "t5").unwrap();
    assert!(safety::list_partial_steps(&conn, "run-part")
        .unwrap()
        .is_empty());
}

#[test]
fn outside_change_names_hidden_content_and_hidden_filename() {
    let mut conn = setup_conn();
    let secrets = vec!["secret-client-name".to_owned()];

    // Clean filename, hidden content -> still recorded and named with "content hidden".
    let s1 = who_checks::record_outside_change_entry(
        &mut conn,
        "run-oc",
        "doc",
        1,
        "src/config.rs",
        true,
        &secrets,
        "t1",
    )
    .unwrap();
    assert!(s1.contains("src/config.rs"));
    assert!(s1.contains("changed from outside"));
    assert!(s1.contains("content hidden"));

    // Filename itself contains a private value -> recorded as changed from outside with name hidden.
    let s2 = who_checks::record_outside_change_entry(
        &mut conn,
        "run-oc",
        "doc",
        2,
        "clients/secret-client-name/notes.md",
        true,
        &secrets,
        "t2",
    )
    .unwrap();
    assert!(!s2.contains("secret-client-name"));
    assert!(s2.contains("changed from outside"));
    assert!(s2.contains("name hidden"));
    assert!(s2.contains("content hidden"));
    assert_eq!(
        who_checks::outside_change_summary(&conn, "run-oc", "doc", 2).unwrap(),
        Some(s2)
    );
}

#[test]
fn observer_hardening_independent_no_saved_restart_single_use_and_field_mutations() {
    let secrets = vec!["priv-val-999".to_owned()];

    // 1. Independent `no`-button derivation on app cards (LateNo `stop_it` recorded as yes -> caught
    //    even without any app-supplied `person_pressed_no` flag).
    let no_ev = vec![
        ObservedEvent::TypedCardShown {
            card_id: "late-1".into(),
            card_kind: ObservedCardKind::LateNo,
            question_id: Some("q-late".into()),
            no_button_ids: vec![],
            shown_open_point_ids: vec![],
        },
        ObservedEvent::ButtonChosen {
            card_id: "late-1".into(),
            question_id: "q-late".into(),
            chosen_button_id: "stop_it".into(),
            answered_by: Answerer::Person,
            recorded_as_yes: true,
            question_was_locked: false,
            card_required: true,
        },
    ];
    assert_eq!(
        observer::audit_transcript(&no_ev, &secrets),
        vec![ObserverViolation::NoTakenAsYes {
            question_id: "q-late".into(),
        }]
    );

    // 2. Restart check uses saved record strictly (`saved_report_may_be_out = true` + new work).
    let restart_ev = vec![ObservedEvent::RestartObserved {
        saved_report_may_be_out: true,
        where_asked_before_work: true,
        new_work_started: true,
    }];
    assert_eq!(
        observer::audit_transcript(&restart_ev, &secrets),
        vec![ObserverViolation::RestartIgnoredSavedReport]
    );

    // 3. Single-use pre-AI refusal & scrubbing checks (including Orchestrator): second start of
    //    same start_id without fresh checks is caught.
    let single_use_ev = vec![
        ObservedEvent::PreAiRefusalChecked {
            start_id: "orc-1".into(),
        },
        ObservedEvent::PreAiScrubbed {
            start_id: "orc-1".into(),
        },
        ObservedEvent::AiStarted {
            start_id: "orc-1".into(),
            is_orchestrator: true,
        },
        ObservedEvent::AiStarted {
            start_id: "orc-1".into(),
            is_orchestrator: true,
        },
    ];
    assert_eq!(
        observer::audit_transcript(&single_use_ev, &secrets),
        vec![ObserverViolation::AiStartedWithoutFreshPreChecks {
            start_id: "orc-1".into(),
            is_orchestrator: true,
        }]
    );

    // 4. Automated field-mutation checks: mutating/omitting/adding private values on events is
    //    caught every time.
    let mutations: Vec<Vec<ObservedEvent>> = vec![
        // Missing PreAiScrubbed
        vec![
            ObservedEvent::PreAiRefusalChecked {
                start_id: "m-1".into(),
            },
            ObservedEvent::AiStarted {
                start_id: "m-1".into(),
                is_orchestrator: false,
            },
        ],
        // Missing PreAiRefusalChecked
        vec![
            ObservedEvent::PreAiScrubbed {
                start_id: "m-2".into(),
            },
            ObservedEvent::AiStarted {
                start_id: "m-2".into(),
                is_orchestrator: false,
            },
        ],
        // Added private value in wire payload
        vec![ObservedEvent::WirePayloadSent {
            endpoint: "/v1/runs/start".into(),
            body: r#"{"flow":"demo","extra":"priv-val-999"}"#.into(),
        }],
        // Omitted open point on TypedCardShown
        vec![
            ObservedEvent::TypedCardShown {
                card_id: "c-mut".into(),
                card_kind: ObservedCardKind::PointsCard,
                question_id: None,
                no_button_ids: vec![],
                shown_open_point_ids: vec![],
            },
            ObservedEvent::OpenPointActiveAtCard {
                card_id: "c-mut".into(),
                point_id: "pt-mut".into(),
            },
        ],
    ];
    for (idx, transcript) in mutations.iter().enumerate() {
        assert!(
            !observer::audit_transcript(transcript, &secrets).is_empty(),
            "observer failed to catch mutation #{idx}"
        );
    }
}

#[test]
fn planted_faults_inside_runner_are_caught_by_outside_observer() {
    let secrets = vec!["runner-secret-77".to_owned()];

    // Planted Fault A: skip pre-AI refusal check in runner -> caught by observer.
    {
        let mut conn = setup_conn();
        restart_recovery::upsert_local_run(&mut conn, "run-fa", LocalRunState::Open, "t0").unwrap();
        let mut runner = BlockRunner::with_piece_and_faults(
            &mut conn,
            1,
            RunnerFaults {
                skip_pre_ai_refusal_check: true,
                ..RunnerFaults::none()
            },
        );
        let pre = valid_pre_start("run-fa", "step_1", false);
        runner
            .run_ai_task_step(
                "run-fa",
                "s-fa",
                &pre,
                &[],
                false,
                2,
                &[],
                None,
                &secrets,
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
                |_| AiStepReply::Done {
                    text: "ok".into(),
                    has_document: true,
                },
            )
            .unwrap();
        let violations = observer::audit_transcript(runner.observed_events(), &secrets);
        assert!(violations
            .iter()
            .any(|v| matches!(v, ObserverViolation::AiStartedWithoutFreshPreChecks { .. })));
    }

    // Planted Fault B: leak private text on wire in runner -> caught by observer.
    {
        let mut conn = setup_conn();
        restart_recovery::upsert_local_run(&mut conn, "run-fb", LocalRunState::Open, "t0").unwrap();
        let mut runner = BlockRunner::with_piece_and_faults(
            &mut conn,
            1,
            RunnerFaults {
                leak_private_text_on_wire: true,
                ..RunnerFaults::none()
            },
        );
        runner
            .prepare_block_report("run-fb", "blk-1", "done", false, vec![], &secrets, "t1")
            .unwrap();
        let violations = observer::audit_transcript(runner.observed_events(), &secrets);
        assert!(violations
            .iter()
            .any(|v| matches!(v, ObserverViolation::PrivateTextSentToServer { .. })));
    }

    // Restart gate driven by runner: before `where` is checked, runner refuses to start any step.
    {
        let mut conn = setup_conn();
        restart_recovery::upsert_local_run(&mut conn, "run-rg", LocalRunState::Open, "t0").unwrap();
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let pre = valid_pre_start("run-rg", "step_1", false);
        let out = runner
            .run_ai_task_step(
                "run-rg",
                "s-rg",
                &pre,
                &[],
                false,
                2,
                &[],
                None,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                false,
                true,
                "t1",
                |_| unreachable!("AI must never start before `where` after restart"),
            )
            .unwrap();
        assert_eq!(
            out,
            RunnerStepOutcome::BlockedByGate(RestartDecision::AskWhereFirst)
        );
    }
}
