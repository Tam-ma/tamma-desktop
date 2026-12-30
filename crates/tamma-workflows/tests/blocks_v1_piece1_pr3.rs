//! Integration tests for `blocks.v1` piece 1, PR 3 (Guarantees 8–11):
//! - Guarantee 8 (`taken-back`, tests 28, 29, 35)
//! - Guarantee 9 (`who-checks`, test 16)
//! - Guarantee 10 (`open-wish`)
//! - Guarantee 11 (`choice-with-words`, tests 12, 22, 25)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use rusqlite::{params, Connection};

use tamma_workflows::blocks_v1::approvals::{Answerer, OpenPointKind};
use tamma_workflows::blocks_v1::choice_with_words::{
    self, ChoiceWithWordsOutcome, WordsRequirement,
};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::pre_start;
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
    pre_start::ensure_tables(&conn).unwrap();
    taken_back::ensure_tables(&conn).unwrap();
    who_checks::ensure_tables(&conn).unwrap();
    open_wish::ensure_tables(&conn).unwrap();
    choice_with_words::ensure_tables(&conn).unwrap();
    conn
}

fn seed_ai_start(conn: &Connection, start_id: &str, run_id: &str, step_id: &str, is_orc: bool) {
    conn.execute(
        "INSERT INTO blocks_v1_ai_starts (
            start_id, run_id, step_id, is_orchestrator, program, program_version,
            account_id, work_kind, started_at, finished_at
        ) VALUES (?1, ?2, ?3, ?4, 'claude', '1.0', 'acct-1', 'write', 't0', NULL)",
        params![start_id, run_id, step_id, i64::from(is_orc)],
    )
    .unwrap();
}

#[test]
fn taken_back_stops_step_as_not_allowed_handles_result_race_and_hands_over_orchestrator() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let mut conn = setup_conn();

    seed_ai_start(&conn, "start-1", "run-tb", "draft", false);
    seed_ai_start(&conn, "start-2", "run-tb", "draft", false);
    seed_ai_start(&conn, "start-chk", "run-tb", "review_doc", false);
    seed_ai_start(&conn, "start-orc", "run-tb", "ask_orc", true);

    // Ownership validation: wrong run, wrong step, or wrong role fails closed.
    assert!(taken_back::record_withdrawal_during_run(
        &mut conn,
        "other-run",
        "start-1",
        "draft",
        false,
        false,
        WithdrawalKind::Permission,
        None,
        &[],
        "t0",
    )
    .is_err());
    assert!(taken_back::record_withdrawal_during_run(
        &mut conn,
        "run-tb",
        "start-1",
        "wrong-step",
        false,
        false,
        WithdrawalKind::Permission,
        None,
        &[],
        "t0",
    )
    .is_err());
    assert!(taken_back::record_withdrawal_during_run(
        &mut conn,
        "run-tb",
        "start-1",
        "draft",
        true,
        false,
        WithdrawalKind::Permission,
        None,
        &[],
        "t0",
    )
    .is_err());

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
        &[],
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

    // Settling the point and replaying the withdrawal does NOT overwrite saved-work summary or
    // reopen the settled open point.
    open_points::settle_points(&mut conn, "run-tb", &["taken-back:start-1".into()], true).unwrap();
    let replay = taken_back::record_withdrawal_during_run(
        &mut conn,
        "run-tb",
        "start-1",
        "draft",
        false,
        false,
        WithdrawalKind::Account,
        Some("overwritten summary"),
        &[],
        "t1b",
    )
    .unwrap();
    assert_eq!(
        replay,
        TakenBackOutcome::StepNotAllowed {
            uses_try: false,
            adds_to_noes: false,
            saved_artifacts_summary: Some("partial draft v1".into()),
        }
    );
    assert!(!open_points::list_points(&conn, "run-tb").unwrap()[0].is_open());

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
            &[],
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
        &[],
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
            &[],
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

    // Author conversation is refused even under AnyFreshStart.
    let author_conv = CheckerIdentity {
        conversation_id: "conv-a".into(),
        model: "model-3".into(),
        provider: "prov-c".into(),
        is_fresh_start: true,
    };
    assert!(matches!(
        who_checks::evaluate_checker(
            &conn,
            "run-wc",
            "doc",
            2,
            WhoMayCheck::AnyFreshStart,
            &author_conv,
        )
        .unwrap(),
        CheckerEligibility::Refused { .. }
    ));

    // Reused session (is_fresh_start = false) is refused under OtherModel/OtherProvider/etc.
    let reused_other_model = CheckerIdentity {
        conversation_id: "conv-c".into(),
        model: "model-3".into(),
        provider: "prov-c".into(),
        is_fresh_start: false,
    };
    assert!(matches!(
        who_checks::evaluate_checker(
            &conn,
            "run-wc",
            "doc",
            2,
            WhoMayCheck::OtherModel,
            &reused_other_model,
        )
        .unwrap(),
        CheckerEligibility::Refused { .. }
    ));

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
            2,
            WhoMayCheck::OtherModel,
            &earlier_model,
        )
        .unwrap(),
        CheckerEligibility::Refused { .. }
    ));

    // Durable outside-change attribution allows any fresh-start AI and stores scrubbed paths.
    who_checks::record_outside_change(
        &mut conn,
        "run-wc",
        "doc",
        3,
        "modified externally: src/main.rs (token-secret-xyz)",
        &["token-secret-xyz".into()],
        "t2b",
    )
    .unwrap();
    let outside_note = who_checks::outside_change_summary(&conn, "run-wc", "doc", 3)
        .unwrap()
        .unwrap();
    assert!(outside_note.contains("src/main.rs"));
    assert!(!outside_note.contains("token-secret-xyz"));
    assert_eq!(
        who_checks::evaluate_checker(
            &conn,
            "run-wc",
            "doc",
            3,
            WhoMayCheck::OtherModel,
            &earlier_model,
        )
        .unwrap(),
        CheckerEligibility::Allowed
    );
    // Author conversation is STILL refused even on externally changed v3.
    assert!(matches!(
        who_checks::evaluate_checker(
            &conn,
            "run-wc",
            "doc",
            3,
            WhoMayCheck::OtherModel,
            &author_conv,
        )
        .unwrap(),
        CheckerEligibility::Refused { .. }
    ));

    let fresh_other = CheckerIdentity {
        conversation_id: "conv-d".into(),
        model: "model-3".into(),
        provider: "prov-c".into(),
        is_fresh_start: true,
    };

    // Missing diff or empty digests cannot pass.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_1",
            WhoMayCheck::OtherModel,
            Some(&fresh_other),
            false,
            2,
            "d2",
            2,
            "d2",
            "good",
            "good",
            "t3",
        )
        .unwrap(),
        CheckOutcome::VoidedMissingEvidence
    );
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_1",
            WhoMayCheck::OtherModel,
            Some(&fresh_other),
            true,
            2,
            "",
            2,
            "",
            "good",
            "good",
            "t3",
        )
        .unwrap(),
        CheckOutcome::VoidedMissingEvidence
    );

    // Ineligible checker cannot record a passing verdict.
    assert!(matches!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_1",
            WhoMayCheck::OtherModel,
            Some(&earlier_model),
            true,
            2,
            "d2",
            2,
            "d2",
            "good",
            "good",
            "t3",
        )
        .unwrap(),
        CheckOutcome::RefusedIneligibleChecker { .. }
    ));

    // Content changed while check ran -> VoidedContentChanged.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_1",
            WhoMayCheck::OtherModel,
            Some(&fresh_other),
            true,
            2,
            "d2",
            3,
            "d3",
            "good",
            "good",
            "t3",
        )
        .unwrap(),
        CheckOutcome::VoidedContentChanged
    );

    // Test 16: two checks of one work, one passes and one fails then is later disallowed ->
    // failed verdict stays failed, open point stays open, and NOT all passed.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_1",
            WhoMayCheck::OtherModel,
            Some(&fresh_other),
            true,
            2,
            "d2",
            2,
            "d2",
            "good",
            "good",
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
            WhoMayCheck::OtherModel,
            Some(&fresh_other),
            true,
            2,
            "d2",
            2,
            "d2",
            "needs_work",
            "good",
            "t5",
        )
        .unwrap(),
        CheckOutcome::RecordedNotGood
    );
    // Later `not_allowed` does NOT overwrite `not_good`.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_2",
            WhoMayCheck::OtherModel,
            None,
            true,
            2,
            "d2",
            2,
            "d2",
            "not_allowed",
            "good",
            "t6",
        )
        .unwrap(),
        CheckOutcome::RecordedNotGood
    );
    assert!(!who_checks::all_checks_passed_for_version(
        &conn,
        "run-wc",
        "doc",
        &["check_1", "check_2"],
        2,
    )
    .unwrap());
    assert!(open_points::list_points(&conn, "run-wc")
        .unwrap()
        .iter()
        .any(|p| p.point_id == "check:doc:check_2" && p.is_open()));

    // Stale non-passing verdict with empty digests is still rejected on version mismatch.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_2",
            WhoMayCheck::OtherModel,
            None,
            true,
            1,
            "",
            2,
            "",
            "not_allowed",
            "good",
            "t6b",
        )
        .unwrap(),
        CheckOutcome::VoidedContentChanged
    );

    // Passing `check_2` on v3 closes the check point that was opened on v2.
    assert_eq!(
        who_checks::record_check_result(
            &mut conn,
            "run-wc",
            "doc",
            "check_2",
            WhoMayCheck::OtherModel,
            Some(&fresh_other),
            true,
            3,
            "d3",
            3,
            "d3",
            "good",
            "good",
            "t7",
        )
        .unwrap(),
        CheckOutcome::RecordedPassed
    );
    assert!(open_points::list_points(&conn, "run-wc")
        .unwrap()
        .iter()
        .any(|p| p.point_id == "check:doc:check_2" && !p.is_open()));
}

#[test]
fn open_wish_keeps_prohibitions_after_settle_scrubs_secrets_and_syncs_cards() {
    let mut conn = setup_conn();
    let secrets = vec!["super-secret-value".to_owned()];

    open_wish::record_open_wish(
        &mut conn,
        "run-w",
        "w-1",
        "Add summary table using super-secret-value; never touch billing.rs",
        Some("never touch billing.rs"),
        false,
        &secrets,
        "t1",
    )
    .unwrap();
    let wishes = open_wish::list_wishes(&conn, "run-w").unwrap();
    assert!(!wishes[0].words.contains("super-secret-value"));
    let pts = open_points::list_points(&conn, "run-w").unwrap();
    assert!(!pts[0].reason.contains("super-secret-value"));
    let formatted = open_wish::format_wishes_for_step(&wishes);
    assert!(formatted.iter().any(|s| s.starts_with("[open wish]")));
    assert!(formatted
        .iter()
        .any(|s| s == "[still forbidden] never touch billing.rs"));

    // Settled via ordinary `open_points::settle_points`: task is settled in `blocks_v1_wishes`
    // too, while prohibition STILL holds!
    open_points::settle_points(&mut conn, "run-w", &["wish:w-1".into()], false).unwrap();
    let wishes_after = open_wish::list_wishes(&conn, "run-w").unwrap();
    assert!(wishes_after[0].task_settled);
    let formatted_after = open_wish::format_wishes_for_step(&wishes_after);
    assert!(!formatted_after.iter().any(|s| s.starts_with("[open wish]")));
    assert!(formatted_after
        .iter()
        .any(|s| s == "[still forbidden] never touch billing.rs"));

    // Withdrawn answer words become information only AND update the card point reason.
    open_wish::record_open_wish(
        &mut conn,
        "run-w",
        "w-2",
        "Use dark theme",
        None,
        false,
        &[],
        "t2",
    )
    .unwrap();
    open_wish::mark_wish_info_only(&mut conn, "run-w", "w-2").unwrap();
    let wishes_info = open_wish::list_wishes(&conn, "run-w").unwrap();
    let formatted_info = open_wish::format_wishes_for_step(&wishes_info);
    assert!(formatted_info
        .iter()
        .any(|s| s == "[information only, not an order] Use dark theme"));
    let pts_after = open_points::list_points(&conn, "run-w").unwrap();
    let w2_pt = pts_after.iter().find(|p| p.point_id == "wish:w-2").unwrap();
    assert!(w2_pt.reason.contains("information only"));
}

#[test]
fn choice_with_words_blocks_orchestrator_and_level_scrubs_words_and_records_no_refusal() {
    let mut conn = setup_conn();
    let secrets = vec!["my-private-token".to_owned()];

    // Orchestrator and Level never take a choice that takes words.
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
            &[],
            "t1",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::OrchestratorCannotTakeWords
    );
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-lvl",
            "q-1",
            "revise",
            false,
            WordsRequirement::MustBeFilled,
            Some("auto words"),
            Answerer::Level,
            false,
            &[],
            "t1b",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::LevelCannotTakeWords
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
            &[],
            "t2",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::WordsRequired
    );

    // Test 12: `no` with words while a file changed before handling -> durably records refusal,
    // scrubs private values, records wish, and re-asks.
    assert_eq!(
        choice_with_words::handle_choice_with_words(
            &mut conn,
            "run-cw",
            "wd-race",
            "q-1",
            "reject",
            true,
            WordsRequirement::MayStayEmpty,
            Some("keep old API without my-private-token"),
            Answerer::Person,
            true,
            &secrets,
            "t3",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::NoWithWordsReaskAfterChange {
            wish_id: "no-words:wd-race".into()
        }
    );
    assert!(refusals::is_text_refused(&conn, "run-cw", "q-1").unwrap());
    let wishes = open_wish::list_wishes(&conn, "run-cw").unwrap();
    assert_eq!(wishes.len(), 1);
    assert!(!wishes[0].words.contains("my-private-token"));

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
            &[],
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
            None,
            Answerer::Level,
            false,
            &[],
            "t5",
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
            "wd-person",
            "q-2",
            "revise",
            false,
            WordsRequirement::MustBeFilled,
            Some("focus on edge cases with my-private-token"),
            Answerer::Person,
            false,
            &secrets,
            "t6",
        )
        .unwrap(),
        ChoiceWithWordsOutcome::Accepted {
            word_id: Some("wd-person".into()),
            resets_orchestrator_help_for_first_step: true,
        }
    );

    // Words are scrubbed and stay undelivered until an AI step actually marks them delivered.
    let pending = choice_with_words::undelivered_words(&conn, "run-cw").unwrap();
    let (_, stored) = pending.iter().find(|(id, _)| id == "wd-person").unwrap();
    assert!(!stored.contains("my-private-token"));
    assert!(stored.contains("[REDACTED]"));
    choice_with_words::mark_words_delivered_to_ai(&mut conn, "run-cw", &["wd-person".into()])
        .unwrap();
    let after = choice_with_words::undelivered_words(&conn, "run-cw").unwrap();
    assert!(!after.iter().any(|(id, _)| id == "wd-person"));
}
