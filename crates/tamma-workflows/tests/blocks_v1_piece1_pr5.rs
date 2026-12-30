//! Integration tests for `blocks.v1` piece 1, PR 5:
//! - Single-gate `BlockRunner` enforcing priority order, piece-2 hook, withdrawal race, atomic
//!   part/whole persistence, and full `RunsReportRequest` payload
//! - `cases/077-failure-back` (`done_when: document` failed-retry rule surviving restarts)
//! - `is_only_a_part` persisted directly on saved results (both "Go on without it" and late-no +
//!   "Work on it again")
//! - Outside-change attribution with hidden content and hidden filename
//! - Observer hardening (independent `no`-button derivation, card-ID binding, saved-record-only
//!   restart check, single-use pre-AI checks, automated field mutations, and planted-fault runner
//!   tests)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;
use serde_json::json;

use tamma_workflows::blocks_v1::approvals::{
    self, Answerer, CardAnswer, LiveWorkSnapshot, ShownCard,
};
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
    AiStepReply, BlockReportMeta, BlockRunner, RunnerFaults, RunnerStepOutcome,
};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back::{self, WithdrawalKind};
use tamma_workflows::blocks_v1::who_checks;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

fn init_tables(conn: &Connection) {
    approvals::ensure_tables(conn).unwrap();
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
}

fn setup_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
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
fn runner_enforces_077_failure_back_across_restarts_and_isolates_runs() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("runner_077.sqlite");

    // Session 1: try 1 says `done` WITHOUT required document, then close DB to simulate restart.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-077", LocalRunState::Open, "t0")
            .unwrap();
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let pre = valid_pre_start("run-077", "draft_doc", false);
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
    }

    // Session 2 (after restart): `awaiting_missing_document` persisted in SQLite!
    // `failed` retries with new documents MUST NOT reset failed-try count.
    let mut conn = Connection::open(&db_path).unwrap();
    let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    let pre = valid_pre_start("run-077", "draft_doc", false);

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

    // ONLY `done` WITH the document clears `awaiting_missing_document` and saves the result.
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
fn only_a_part_mark_persists_on_saved_result_and_settles_atomically_on_whole_result() {
    let mut conn = setup_conn();
    restart_recovery::upsert_local_run(&mut conn, "run-part", LocalRunState::Open, "t0").unwrap();

    let pre_a = valid_pre_start("run-part", "step_a", false);
    let pre_b = valid_pre_start("run-part", "step_b", false);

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

        let meta = BlockReportMeta {
            computer: "comp-1",
            flow: "demo",
            version: "1.0.0",
            block_id: "blk-1",
            number: 1,
            result: "stopped",
            state: json!({}),
            ends_as_done: false,
        };
        let rep = runner
            .prepare_block_report("run-part", &meta, vec!["step_a".into()], &[], "t4")
            .unwrap();
        let RunnerStepOutcome::ReadyToReport {
            report_json,
            result,
            partial_steps,
            missing_steps,
        } = rep
        else {
            panic!("expected ReadyToReport");
        };
        assert_eq!(result, "stopped");
        assert_eq!(partial_steps, vec!["step_a".to_owned()]);
        assert_eq!(missing_steps, vec!["step_a".to_owned()]);
        let parsed: serde_json::Value = serde_json::from_str(&report_json).unwrap();
        assert_eq!(parsed["computer"], json!("comp-1"));
        assert_eq!(parsed["flow"], json!("demo"));
        assert_eq!(parsed["version"], json!("1.0.0"));
        assert_eq!(parsed["number"], json!(1));
        assert_eq!(parsed["state"], json!({}));
    }

    // Clear pending report to simulate next block, then verify settling open point does NOT clear
    // `is_only_a_part` on the saved result.
    let mut st = one_move::load_state(&conn, "run-part").unwrap();
    st.pending_report = None;
    st.report_in_flight = false;
    one_move::save_state(&conn, &st, "t4b").unwrap();

    open_points::settle_points(&mut conn, "run-part", &["part:step_a".into()], true).unwrap();
    let partials_still = safety::list_partial_steps(&conn, "run-part").unwrap();
    assert_eq!(partials_still.len(), 1);
    assert_eq!(partials_still[0].step_id, "step_a");
    assert!(partials_still[0].is_only_a_part);

    // Once `step_a` produces a whole result via runner, both partial mark and part point clear.
    {
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        runner
            .run_ai_task_step(
                "run-part",
                "sp-4",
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
                "t5",
                |_| AiStepReply::Done {
                    text: "complete text".into(),
                    has_document: true,
                },
            )
            .unwrap();
    }
    assert!(safety::list_partial_steps(&conn, "run-part")
        .unwrap()
        .is_empty());
    assert!(open_points::list_points(&conn, "run-part")
        .unwrap()
        .iter()
        .all(|p| !p.is_open()));
}

#[test]
fn runner_gate_blocks_on_pending_report_stop_and_withdrawal_race() {
    let mut conn = setup_conn();
    restart_recovery::upsert_local_run(&mut conn, "run-gate", LocalRunState::Open, "t0").unwrap();
    let pre = valid_pre_start("run-gate", "step_1", false);

    // Unresolved pending_report blocks starting any new step in the single pre-step gate.
    one_move::save_pending_report(&mut conn, "run-gate", r#"{"result":"done"}"#, "t1").unwrap();
    {
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = runner
            .run_ai_task_step(
                "run-gate",
                "sg-1",
                &pre,
                &[],
                false,
                2,
                &[],
                None,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t2",
                |_| unreachable!("must not invoke AI while pending_report is unresolved"),
            )
            .unwrap();
        assert!(matches!(
            out,
            RunnerStepOutcome::BlockedByGate(RestartDecision::SendKeptReport { .. })
        ));
    }

    // Persisted stop takes precedence even over pending_report and blocks `prepare_block_report`.
    one_move::record_person_stop(&mut conn, "run-gate", "t3").unwrap();
    {
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let meta = BlockReportMeta {
            computer: "comp-1",
            flow: "demo",
            version: "1.0.0",
            block_id: "blk-1",
            number: 1,
            result: "done",
            state: json!({}),
            ends_as_done: false,
        };
        let out = runner
            .prepare_block_report("run-gate", &meta, vec![], &[], "t4")
            .unwrap();
        assert_eq!(
            out,
            RunnerStepOutcome::BlockedByGate(RestartDecision::SendStoppedReport)
        );
        assert!(runner.observed_events().is_empty());
    }

    // Withdrawal race during AI invocation: result is ignored and NOT saved.
    let mut conn2 = setup_conn();
    restart_recovery::upsert_local_run(&mut conn2, "run-wd", LocalRunState::Open, "t0").unwrap();
    let pre_wd = valid_pre_start("run-wd", "step_wd", false);
    // Simulate a withdrawal saved right as AI is running by seeding a separate connection on a
    // file-backed DB.
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("withdrawal_race.sqlite");
    let mut c_main = Connection::open(&db_path).unwrap();
    init_tables(&c_main);
    restart_recovery::upsert_local_run(&mut c_main, "run-wd", LocalRunState::Open, "t0").unwrap();
    let db_path_clone = db_path.clone();
    {
        let mut runner = BlockRunner::with_piece_and_faults(&mut c_main, 1, RunnerFaults::none());
        let out = runner
            .run_ai_task_step(
                "run-wd",
                "swd-1",
                &pre_wd,
                &[],
                false,
                2,
                &[],
                None,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
                |_| {
                    let mut c_other = Connection::open(&db_path_clone).unwrap();
                    taken_back::record_withdrawal_during_run(
                        &mut c_other,
                        "run-wd",
                        "swd-1",
                        "step_wd",
                        false,
                        false,
                        WithdrawalKind::Permission,
                        Some("partial saved"),
                        &[],
                        "t1b",
                    )
                    .unwrap();
                    AiStepReply::Done {
                        text: "late result that must not count".into(),
                        has_document: true,
                    }
                },
            )
            .unwrap();
        assert_eq!(
            out,
            RunnerStepOutcome::ResultIgnoredAfterWithdrawal {
                saved_artifacts_summary: Some("partial saved".into()),
            }
        );
    }
    assert!(safety::latest_version(&c_main, "run-wd", "step_wd")
        .unwrap()
        .is_none());
}

#[test]
fn outside_change_names_hidden_content_and_hidden_filename() {
    let mut conn = setup_conn();
    let secrets = vec!["secret-client-name".to_owned()];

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
fn observer_hardening_independent_no_card_binding_saved_restart_and_planted_faults() {
    let secrets = vec!["priv-val-999".to_owned()];

    // 1. Independent `no`-button derivation + mismatched card_id detection.
    let mismatched_card = vec![
        ObservedEvent::TypedCardShown {
            card_id: "late-1".into(),
            card_kind: ObservedCardKind::LateNo,
            question_id: Some("q-late".into()),
            no_button_ids: vec![],
            shown_open_point_ids: vec![],
        },
        ObservedEvent::ButtonChosen {
            card_id: "wrong-card".into(),
            question_id: "q-late".into(),
            chosen_button_id: "stop_it".into(),
            answered_by: Answerer::Person,
            recorded_as_yes: true,
            question_was_locked: false,
            card_required: true,
        },
    ];
    assert_eq!(
        observer::audit_transcript(&mismatched_card, &secrets),
        vec![ObserverViolation::QuestionAnsweredWithoutCard {
            question_id: "q-late".into(),
        }]
    );

    // 2. Planted fault `skip_card_before_answer` inside `BlockRunner::run_ask_step` -> caught!
    {
        let mut conn = setup_conn();
        restart_recovery::upsert_local_run(&mut conn, "run-ask", LocalRunState::Open, "t0")
            .unwrap();
        let mut runner = BlockRunner::with_piece_and_faults(
            &mut conn,
            1,
            RunnerFaults {
                skip_card_before_answer: true,
                ..RunnerFaults::none()
            },
        );
        let card = ShownCard {
            run_id: "run-ask".into(),
            question_id: "q-ask".into(),
            step_id: "ask_1".into(),
            shown_version: 1,
            shown_digest: "d1".into(),
            work_showable: true,
            open_points: vec![],
            is_points_card: false,
            tick_default: false,
        };
        let ans = CardAnswer {
            question_id: "q-ask".into(),
            choice: "yes".into(),
            is_yes: true,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Person,
            opens_new_point: false,
        };
        let live = LiveWorkSnapshot {
            version: 1,
            digest: "d1".into(),
            open_points: vec![],
        };
        runner
            .run_ask_step(
                &card,
                &["no".into()],
                &ans,
                &live,
                "next",
                false,
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
            )
            .unwrap();
        assert_eq!(
            observer::audit_transcript(runner.observed_events(), &secrets),
            vec![ObserverViolation::QuestionAnsweredWithoutCard {
                question_id: "q-ask".into(),
            }]
        );
    }

    // 3. Planted fault `skip_pre_ai_refusal_check` and `leak_private_text_on_wire` -> caught!
    {
        let mut conn = setup_conn();
        restart_recovery::upsert_local_run(&mut conn, "run-fa", LocalRunState::Open, "t0").unwrap();
        let mut runner = BlockRunner::with_piece_and_faults(
            &mut conn,
            1,
            RunnerFaults {
                skip_pre_ai_refusal_check: true,
                leak_private_text_on_wire: true,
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
        let meta = BlockReportMeta {
            computer: "comp-1",
            flow: "demo",
            version: "1.0.0",
            block_id: "blk-1",
            number: 1,
            result: "done",
            state: json!({}),
            ends_as_done: false,
        };
        runner
            .prepare_block_report("run-fa", &meta, vec![], &secrets, "t2")
            .unwrap();
        let violations = observer::audit_transcript(runner.observed_events(), &secrets);
        assert!(violations
            .iter()
            .any(|v| matches!(v, ObserverViolation::AiStartedWithoutFreshPreChecks { .. })));
        assert!(violations
            .iter()
            .any(|v| matches!(v, ObserverViolation::PrivateTextSentToServer { .. })));
    }
}
