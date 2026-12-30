//! Integration tests for `blocks.v1` piece 1, PR 3 (Guarantees 8–11):
//! - Guarantee 8 (`taken-back`, tests 28, 29, 35)
//! - Guarantee 9 (`who-checks`, test 16)
//! - Guarantee 10 (`open-wish`)
//! - Guarantee 11 (`choice-with-words`, tests 12, 22, 25)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::Connection;

use tamma_workflows::blocks_v1::approvals::{Answerer, OpenPointKind};
use tamma_workflows::blocks_v1::choice_with_words::{
    self, ChoiceWithWordsOutcome, WordsRequirement,
};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::taken_back::{self, TakenBackOutcome, WithdrawalKind};
use tamma_workflows::blocks_v1::who_checks::{
    self, AuthorRecord, CheckOutcome, CheckerEligibility, CheckerIdentity, WhoMayCheck,
};
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

fn setup_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    one_move::ensure_tables(&conn).unwrap();
    refusals::ensure_tables(&conn).unwrap();
    open_points::ensure_tables(&conn).unwrap();
    taken_back::ensure_tables(&conn).unwrap();
    who_checks::ensure_tables(&conn).unwrap();
    open_wish::ensure_tables(&conn).unwrap();
    choice_with_words::ensure_tables(&conn).unwrap();
    conn
}

#[test]
fn taken_back_stops_step_as_not_allowed_handles_result_race_and_hands_over_orchestrator() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let mut conn = setup_conn();

    // Test 28: permission/account/level taken back while step runs -> not_allowed, no try, no noes,
    // opens unseen NotDone point naming saved work.
    let res = taken_back::record_withdrawal_during_run(
        &mut conn,
        "run-tb",
        "start-1",
        "draft",
        false,
        false,
        WithdrawalKind::Permission,
        Some("partial draft v1"),
        "t1",
    )
    .unwrap();
    assert_eq!(
        res,
        TakenBackOutcome::StepNotAllowed {
            uses_try: false,
            adds_to_noes: false,
            saved_artifacts_summary: Some("partial draft v1".into()),
        }
    );
    assert!(refusals::list_run_refusals(&conn, "run-tb")
        .unwrap()
        .is_empty());
    let pts = open_points::list_points(&conn, "run-tb").unwrap();
    assert_eq!(pts.len(), 1);
    assert_eq!(pts[0].kind, OpenPointKind::NotDone);
    assert!(pts[0].reason.contains("partial draft v1"));

    // Test 29a: withdrawal saved first -> late AI result is ignored.
    assert_eq!(
        taken_back::try_accept_ai_result(&mut conn, "run-tb", "start-1", "t2").unwrap(),
        TakenBackOutcome::LateResultIgnored {
            saved_artifacts_summary: Some("partial draft v1".into()),
        }
    );

    // Test 29b: AI result saved first -> later withdrawal sees ResultAlreadyAccepted.
    assert_eq!(
        taken_back::try_accept_ai_result(&mut conn, "run-tb", "start-2", "t3").unwrap(),
        TakenBackOutcome::ResultAccepted
    );
    assert_eq!(
        taken_back::record_withdrawal_during_run(
            &mut conn,
            "run-tb",
            "start-2",
            "draft",
            false,
            false,
            WithdrawalKind::Account,
            None,
            "t4",
        )
        .unwrap(),
        TakenBackOutcome::ResultAlreadyAccepted
    );

    // Test 28 (check): check stopped by withdrawal opens a Check point (not done).
    taken_back::record_withdrawal_during_run(
        &mut conn,
        "run-tb",
        "start-chk",
        "review_doc",
        false,
        true,
        WithdrawalKind::Level,
        None,
        "t5",
    )
    .unwrap();
    let pts = open_points::list_points(&conn, "run-tb").unwrap();
    assert!(pts
        .iter()
        .any(|p| p.point_id == "taken-back:start-chk" && p.kind == OpenPointKind::Check));

    // Test 35: permission taken back while Orchestrator is thinking -> OrchestratorHandover, no try.
    assert_eq!(
        taken_back::record_withdrawal_during_run(
            &mut conn,
            "run-tb",
            "start-orc",
            "ask_orc",
            true,
            false,
            WithdrawalKind::Permission,
            None,
            "t6",
        )
        .unwrap(),
        TakenBackOutcome::OrchestratorHandover { uses_try: false }
    );
}

#[test]
fn who_checks_retains_earlier_authors_handles_outside_changes_and_independent_checks() {
    let mut conn = setup_conn();

    // v1 written by conv-a / model-1 / prov-a; v2 written by conv-b / model-2 / prov-b.
    // Both remain authors for the whole run.
    who_checks::record_work_author(
        &mut conn,
        "run-wc",
        "doc",
        1,
        &AuthorRecord {
            conversation_id: "conv-a".into(),
            model: "model-1".into(),
            provider: "prov-a".into(),
        },
        "t1",
    )
    .unwrap();
    who_checks::record_work_author(
        &mut conn,
        "run-wc",
        "doc",
        2,
        &AuthorRecord {
            conversation_id: "conv-b".into(),
            model: "model-2".into(),
            provider: "prov-b".into(),
        },
        "t2",
    )
    .unwrap();

    // Earlier author model-1 is STILL refused under OtherModel even though v2 was by model-2.
    let earlier_model = CheckerIdentity {
        conversation_id: "conv-c".into(),
        model: "model-1".into(),
        provider: "prov-a".into(),
        is_fresh_start: true,
    };
    assert!(matches!(
        who_checks::evaluate_checker(
            &conn,
            "run-wc",
            "doc",
            WhoMayCheck::OtherModel,
            &earlier_model,
            false,
        )
        .unwrap(),
        CheckerEligibility::Refused { .. }
    ));

    // Outside-changed files may be checked by any AI in a fresh start (including model-1),
    // but NOT in a non-fresh conversation.
    assert_eq!(
        who_checks::evaluate_checker(
            &conn,
            "run-wc",
            "doc",
            WhoMayCheck::OtherModel,
            &earlier_model,
            true,
        )
        .unwrap(),
        CheckerEligibility::Allowed
    );
    let non_fresh = CheckerIdentity {
        is_fresh_start: false,
        ..earlier_model
    };
    assert!(matches!(
        who_checks::evaluate_checker(
            &conn,
            "run-wc",
            "doc",
            WhoMayCheck::OtherModel,
            &non_fresh,
            true,
        )
        .unwrap(),
        CheckerEligibility::Refused { .. }
    ));

    // Content changed while check ran -> VoidedContentChanged.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_1",
            2,
            "d2",
            3,
            "d3",
            "good",
            "good",
            Some("conv-c"),
            "t3",
        )
        .unwrap(),
        CheckOutcome::VoidedContentChanged
    );

    // Test 16: two checks of one work, one passes and one is left out / not_allowed -> NOT all passed.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_1",
            2,
            "d2",
            2,
            "d2",
            "good",
            "good",
            Some("conv-c"),
            "t4",
        )
        .unwrap(),
        CheckOutcome::RecordedPassed
    );
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_2",
            2,
            "d2",
            2,
            "d2",
            "not_allowed",
            "good",
            None,
            "t5",
        )
        .unwrap(),
        CheckOutcome::RecordedLeftOutOrNotAllowed
    );
    assert!(!who_checks::all_checks_passed_for_version(
        &conn,
        "run-wc",
        "doc",
        &["check_1", "check_2"],
        2,
    )
    .unwrap());
}

#[test]
fn open_wish_keeps_prohibitions_after_settle_and_marks_withdrawn_words_info_only() {
    let mut conn = setup_conn();

    open_wish::record_open_wish(
        &mut conn,
        "run-w",
        "w-1",
        "Add summary table; never touch billing.rs",
        Some("never touch billing.rs"),
        false,
        "t1",
    )
    .unwrap();
    let wishes = open_wish::list_wishes(&conn, "run-w").unwrap();
    let formatted = open_wish::format_wishes_for_step(&wishes);
    assert!(formatted.iter().any(|s| s.starts_with("[open wish]")));
    assert!(formatted
        .iter()
        .any(|s| s == "[still forbidden] never touch billing.rs"));

    // Settled with tick: task is settled, prohibition STILL holds!
    open_wish::settle_wish_task(&mut conn, "run-w", "w-1").unwrap();
    let wishes_after = open_wish::list_wishes(&conn, "run-w").unwrap();
    let formatted_after = open_wish::format_wishes_for_step(&wishes_after);
    assert!(!formatted_after.iter().any(|s| s.starts_with("[open wish]")));
    assert!(formatted_after
        .iter()
        .any(|s| s == "[still forbidden] never touch billing.rs"));

    // Withdrawn answer words become information only (not an order).
    open_wish::record_open_wish(
        &mut conn,
        "run-w",
        "w-2",
        "Use dark theme",
        None,
        false,
        "t2",
    )
    .unwrap();
    open_wish::mark_wish_info_only(&mut conn, "run-w", "w-2").unwrap();
    let wishes_info = open_wish::list_wishes(&conn, "run-w").unwrap();
    let formatted_info = open_wish::format_wishes_for_step(&wishes_info);
    assert!(formatted_info
        .iter()
        .any(|s| s == "[information only, not an order] Use dark theme"));
}

#[test]
fn choice_with_words_blocks_orchestrator_retains_across_look_and_handles_no_with_file_change() {
    let mut conn = setup_conn();

    // Orchestrator never takes a choice with words.
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-0",
            "q-1",
            "revise",
            false,
            WordsRequirement::MayStayEmpty,
            Some("please fix"),
            Answerer::Orchestrator,
            false,
            "t1",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::OrchestratorCannotTakeWords
    );

    // `must_be_filled` rejects empty words.
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-empty",
            "q-1",
            "revise",
            false,
            WordsRequirement::MustBeFilled,
            Some("   "),
            Answerer::Person,
            false,
            "t2",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::WordsRequired
    );

    // Test 12: `no` with words while a file changed before handling -> records wish and re-asks.
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-race",
            "q-1",
            "reject",
            true,
            WordsRequirement::MayStayEmpty,
            Some("keep the old API"),
            Answerer::Person,
            true,
            "t3",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::NoWithWordsReaskAfterChange {
            wish_id: "no-words:wd-race".into()
        }
    );
    assert_eq!(open_wish::list_wishes(&conn, "run-cw").unwrap().len(), 1);

    // Tests 22 & 25: ONLY person answer with words resets Orchestrator help for first step.
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-no-words",
            "q-2",
            "revise",
            false,
            WordsRequirement::MayStayEmpty,
            None,
            Answerer::Person,
            false,
            "t4",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::Accepted {
            word_id: None,
            resets_orchestrator_help_for_first_step: false,
        }
    );
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-level",
            "q-2",
            "accept",
            false,
            WordsRequirement::None,
            Some("auto"),
            Answerer::Level,
            false,
            "t5",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::Accepted {
            word_id: Some("wd-level".into()),
            resets_orchestrator_help_for_first_step: false,
        }
    );
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-person",
            "q-2",
            "revise",
            false,
            WordsRequirement::MustBeFilled,
            Some("focus on edge cases"),
            Answerer::Person,
            false,
            "t6",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::Accepted {
            word_id: Some("wd-person".into()),
            resets_orchestrator_help_for_first_step: true,
        }
    );

    // Words stay undelivered until an AI step actually marks them delivered (surviving look/record).
    let pending = choice_with_words::undelivered_words(&conn, "run-cw").unwrap();
    assert!(pending
        .iter()
        .any(|(id, w)| id == "wd-person" && w == "focus on edge cases"));
    choice_with_words::mark_words_delivered_to_ai(&mut conn, "run-cw", &["wd-person".into()])
        .unwrap();
    let after = choice_with_words::undelivered_words(&conn, "run-cw").unwrap();
    assert!(!after.iter().any(|(id, _)| id == "wd-person"));
}
