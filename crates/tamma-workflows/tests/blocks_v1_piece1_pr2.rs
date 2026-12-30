//! Integration tests for `blocks.v1` piece 1, PR 2:
//! - Guarantee 6 (`open-points`): durable work list & open points, points card, `more`/`sections`,
//!   unfolded status line, unshowable parts, fail-closed unreadable open points.
//! - Guarantee 7 (`before-an-ai-starts`): pre-start look for both step AI and Orchestrator,
//!   durable start record written before launch, single-start yes consumption, unseen egress &
//!   unseen local reads, brief-too-long card.
//! - Project-areas list from git (`project_areas.rs`, test 18).
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

use rusqlite::Connection;

use tamma_workflows::blocks_v1::approvals::OpenPointKind;
use tamma_workflows::blocks_v1::one_move::{self, BegunState};
use tamma_workflows::blocks_v1::open_points::{
    self, CheckStatus, OpenPoint, PersonDecision, PointsCardButton, WorkItem,
};
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ProgramVerification, StartCardButton,
};
use tamma_workflows::blocks_v1::project_areas::{self, AREAS_UNAVAILABLE};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

fn setup_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    one_move::ensure_tables(&conn).unwrap();
    refusals::ensure_tables(&conn).unwrap();
    open_points::ensure_tables(&conn).unwrap();
    pre_start::ensure_tables(&conn).unwrap();
    conn
}

#[test]
fn open_points_blocks_finished_report_reopens_on_later_work_and_enforces_card_rules() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    assert!(!open_points::open_points_block_ai_start());

    let mut conn = setup_conn();
    let item = WorkItem {
        run_id: "run-op".into(),
        item_key: "design_doc".into(),
        version: 1,
        digest: "d1".into(),
        author_conversation_id: Some("conv-1".into()),
        check_status: CheckStatus::NotGood,
        person_decision: PersonDecision::Pending,
        is_changed_files: false,
    };
    let pt_check = OpenPoint {
        run_id: "run-op".into(),
        point_id: "pt-check".into(),
        kind: OpenPointKind::Check,
        reason: "review flagged missing error handling".into(),
        subject_key: "design_doc".into(),
        subject_version: 1,
        settled_for_version: None,
        settled_for_good: false,
        showable: true,
    };
    let pt_wish = OpenPoint {
        run_id: "run-op".into(),
        point_id: "pt-wish".into(),
        kind: OpenPointKind::Wish,
        reason: "use shorter headings".into(),
        subject_key: "design_doc".into(),
        subject_version: 1,
        settled_for_version: None,
        settled_for_good: false,
        showable: true,
    };
    let pt_limit = OpenPoint {
        run_id: "run-op".into(),
        point_id: "pt-limit".into(),
        kind: OpenPointKind::Limit,
        reason: "repair loop reached limit".into(),
        subject_key: "design_doc".into(),
        subject_version: 1,
        settled_for_version: None,
        settled_for_good: false,
        showable: true,
    };
    let pt_unreadable = OpenPoint {
        run_id: "run-op".into(),
        point_id: "pt-msg".into(),
        kind: OpenPointKind::UnreadableMessage,
        reason: "message could not be read".into(),
        subject_key: "msg-1".into(),
        subject_version: 1,
        settled_for_version: None,
        settled_for_good: false,
        showable: true,
    };

    open_points::save_step_work_and_points(
        &mut conn,
        "run-op",
        Some(&item),
        &[pt_check, pt_wish, pt_limit, pt_unreadable],
        false,
        "t1",
    )
    .unwrap();

    // Open points block finished reports (`ends_as_done == true`), not non-done endings.
    assert!(!open_points::can_report_finished(&conn, "run-op", true));
    assert!(open_points::can_report_finished(&conn, "run-op", false));

    // Tick-settling (for_good = false) settles check + wish, NEVER settles UnreadableMessage.
    open_points::settle_points(
        &mut conn,
        "run-op",
        &["pt-check".into(), "pt-wish".into(), "pt-msg".into()],
        false,
    )
    .unwrap();
    // Settling a limit for good ("Go on: the flow now does something else").
    open_points::settle_points(&mut conn, "run-op", &["pt-limit".into()], true).unwrap();

    let after_settle = open_points::list_points(&conn, "run-op").unwrap();
    let by_id = |id: &str| after_settle.iter().find(|p| p.point_id == id).unwrap();
    assert!(!by_id("pt-check").is_open());
    assert!(!by_id("pt-wish").is_open());
    assert!(!by_id("pt-limit").is_open());
    assert!(by_id("pt-msg").is_open());

    // Later work reopens `pt-check`, keeps `pt-wish` and `pt-limit` (settled_for_good) closed!
    let item_v2 = WorkItem {
        version: 2,
        digest: "d2".into(),
        ..item
    };
    open_points::save_step_work_and_points(&mut conn, "run-op", Some(&item_v2), &[], true, "t2")
        .unwrap();
    let after_v2 = open_points::list_points(&conn, "run-op").unwrap();
    let by_id2 = |id: &str| after_v2.iter().find(|p| p.point_id == id).unwrap();
    assert!(by_id2("pt-check").is_open());
    assert!(!by_id2("pt-wish").is_open());
    assert!(!by_id2("pt-limit").is_open());
    assert!(by_id2("pt-msg").is_open());

    // Points card: WorkOnItAgain appears ONLY when block_single_result_no_state == true.
    let card_with_again = open_points::build_points_card(&conn, "run-op", true, None, vec![]);
    assert!(card_with_again
        .buttons
        .contains(&PointsCardButton::WorkOnItAgain));
    assert!(card_with_again
        .summary
        .status_line
        .starts_with("Still open: "));
    assert!(card_with_again
        .summary
        .accepted_as_is_line
        .as_deref()
        .is_some_and(|s| s.starts_with("Taken as they are: ")));

    let card_no_again = open_points::build_points_card(&conn, "run-op", false, None, vec![]);
    assert!(!card_no_again
        .buttons
        .contains(&PointsCardButton::WorkOnItAgain));

    // Unshowable part removes TakeAsIs and explains why.
    let unshowable_part = OpenPoint {
        run_id: "run-part".into(),
        point_id: "pt-part".into(),
        kind: OpenPointKind::Part,
        reason: "only half of the file was produced".into(),
        subject_key: "draft".into(),
        subject_version: 1,
        settled_for_version: None,
        settled_for_good: false,
        showable: false,
    };
    open_points::save_step_work_and_points(
        &mut conn,
        "run-part",
        None,
        &[unshowable_part],
        false,
        "t3",
    )
    .unwrap();
    let part_card = open_points::build_points_card(&conn, "run-part", false, None, vec![]);
    assert!(!part_card.buttons.contains(&PointsCardButton::TakeAsIs));
    assert!(part_card.unshowable_reason.is_some());
    // Attempting to settle an unshowable part (even with for_good = true) leaves it open.
    open_points::settle_points(&mut conn, "run-part", &["pt-part".into()], false).unwrap();
    open_points::settle_points(&mut conn, "run-part", &["pt-part".into()], true).unwrap();
    assert!(open_points::list_points(&conn, "run-part").unwrap()[0].is_open());

    // Cross-run write under another run's lock is rejected.
    let cross_run_pt = OpenPoint {
        run_id: "other-run".into(),
        point_id: "pt-cross".into(),
        kind: OpenPointKind::Failed,
        reason: "x".into(),
        subject_key: "k".into(),
        subject_version: 1,
        settled_for_version: None,
        settled_for_good: false,
        showable: true,
    };
    assert!(open_points::save_step_work_and_points(
        &mut conn,
        "run-part",
        None,
        &[cross_run_pt],
        false,
        "t3b"
    )
    .is_err());

    // Sections extraction: duplicate heading from two texts + missing heading reported cleanly.
    let sections = open_points::extract_sections(
        &["Summary".into(), "Missing Heading".into()],
        &[
            ("step_a".into(), "# Summary\nFrom A\n# Other\nX".into()),
            ("step_b".into(), "## Summary\nFrom B".into()),
        ],
    );
    assert_eq!(sections.len(), 3);
    assert_eq!(sections[0].source_step, "step_a");
    assert_eq!(sections[0].body.as_deref(), Some("From A"));
    assert_eq!(sections[1].source_step, "step_b");
    assert_eq!(sections[1].body.as_deref(), Some("From B"));
    assert_eq!(sections[2].heading, "Missing Heading");
    assert_eq!(sections[2].body, None);

    // Unreadable open points table fails closed: no finished report, only [TryAgain, EndTheRun].
    let empty_conn = Connection::open_in_memory().unwrap();
    assert!(!open_points::can_report_finished(
        &empty_conn,
        "run-x",
        true
    ));
    let unreadable_card = open_points::build_points_card(&empty_conn, "run-x", true, None, vec![]);
    assert!(unreadable_card.summary.unreadable);
    assert_eq!(
        unreadable_card.summary.status_line,
        "It can't be read what is open"
    );
    assert_eq!(
        unreadable_card.buttons,
        vec![PointsCardButton::TryAgain, PointsCardButton::EndTheRun]
    );
}

#[test]
fn before_an_ai_starts_checks_orchestrator_records_start_and_enforces_program_and_yes_limits() {
    let mut conn = setup_conn();
    let good_prog = ProgramVerification {
        program: "claude".into(),
        version: "2.1.358".into(),
        version_tried: true,
        enforces_tools: true,
        disables_builtin_web_tools: true,
        has_unseen_egress: false,
        has_unseen_local_reads: false,
    };

    let base_input = || PreStartInput {
        run_id: "run-pre".into(),
        project_id: "proj-1".into(),
        step_id: "draft".into(),
        work_kind: "write".into(),
        is_orchestrator: false,
        step_allows_web: false,
        account_id: Some("acct-1".into()),
        permission_revoked: false,
        over_spending_limit: false,
        message_waiting: false,
        brief_too_long_for_ai: false,
        has_other_ai_with_larger_window: false,
        program: Some(good_prog.clone()),
    };

    // Orchestrator gets the pre-start look too: missing permission or waiting message takes handover.
    let mut orc_revoked = base_input();
    orc_revoked.is_orchestrator = true;
    orc_revoked.permission_revoked = true;
    assert!(matches!(
        pre_start::check_and_record_ai_start(&mut conn, &orc_revoked, "s-orc-1", "t1").unwrap(),
        PreStartDecision::UseOrchestratorHandover { .. }
    ));

    let mut orc_msg = base_input();
    orc_msg.is_orchestrator = true;
    orc_msg.message_waiting = true;
    assert!(matches!(
        pre_start::check_and_record_ai_start(&mut conn, &orc_msg, "s-orc-2", "t2").unwrap(),
        PreStartDecision::UseOrchestratorHandover { .. }
    ));

    // Program that cannot switch off built-in web tools on a non-web step: cannot_be_allowed = true.
    let mut web_incapable = base_input();
    web_incapable.program = Some(ProgramVerification {
        disables_builtin_web_tools: false,
        ..good_prog.clone()
    });
    match pre_start::check_and_record_ai_start(&mut conn, &web_incapable, "s-web", "t3").unwrap() {
        PreStartDecision::ShowStartCard(card) => {
            assert!(card.cannot_be_allowed);
            assert!(card.buttons.contains(&StartCardButton::EndTheRun));
        }
        other => panic!("expected ShowStartCard, got {other:?}"),
    }

    // Brief too long offers ChooseAnotherAi + EndTheRun.
    let mut too_long = base_input();
    too_long.brief_too_long_for_ai = true;
    too_long.has_other_ai_with_larger_window = true;
    match pre_start::check_and_record_ai_start(&mut conn, &too_long, "s-len", "t4").unwrap() {
        PreStartDecision::ShowStartCard(card) => {
            assert!(card.buttons.contains(&StartCardButton::ChooseAnotherAi));
            assert!(card.buttons.contains(&StartCardButton::EndTheRun));
        }
        other => panic!("expected ShowStartCard, got {other:?}"),
    }

    // Unseen local reads require explicit grant for (project, program, version).
    let mut unseen_reads = base_input();
    unseen_reads.program = Some(ProgramVerification {
        has_unseen_local_reads: true,
        ..good_prog.clone()
    });
    match pre_start::check_and_record_ai_start(&mut conn, &unseen_reads, "s-lr-1", "t5").unwrap() {
        PreStartDecision::ShowStartCard(card) => {
            assert!(card
                .buttons
                .contains(&StartCardButton::AllowLocalReadsForProject));
        }
        other => panic!("expected ShowStartCard, got {other:?}"),
    }
    pre_start::grant_local_reads(&conn, "proj-1", "claude", "2.1.358", "t6").unwrap();

    // Person's prior no to `write` requires single-start yes, consumed on ONE start only.
    refusals::record_no_to_ai_start(&conn, "run-pre", "write", "No write", "t7").unwrap();
    assert!(matches!(
        pre_start::check_and_record_ai_start(&mut conn, &unseen_reads, "s-no-1", "t8").unwrap(),
        PreStartDecision::ShowStartCard(_)
    ));

    refusals::grant_single_start_yes(&conn, "run-pre", "write", "t9").unwrap();
    assert_eq!(
        pre_start::check_and_record_ai_start(&mut conn, &unseen_reads, "s-ok-1", "t10").unwrap(),
        PreStartDecision::StartRecorded {
            start_id: "s-ok-1".into()
        }
    );
    // Start was durably recorded AND `one_move` state advanced to `AiStartWritten`.
    let st = one_move::load_state(&conn, "run-pre").unwrap();
    assert_eq!(
        st.begun,
        BegunState::AiStartWritten {
            step_id: "draft".into()
        }
    );
    // Second start without a new yes is blocked again (single-start yes was used up).
    assert!(matches!(
        pre_start::check_and_record_ai_start(&mut conn, &unseen_reads, "s-ok-2", "t11").unwrap(),
        PreStartDecision::ShowStartCard(_)
    ));

    // A run already finished can never start another AI.
    let mut fin_st = one_move::load_state(&conn, "run-pre").unwrap();
    fin_st.begun = BegunState::RunAlreadyFinished;
    one_move::save_state(&conn, &fin_st, "t12").unwrap();
    assert_eq!(
        pre_start::check_and_record_ai_start(&mut conn, &unseen_reads, "s-fin", "t13").unwrap(),
        PreStartDecision::DeferredToEvent {
            reason: "run_already_finished"
        }
    );
}

#[test]
fn project_areas_list_builds_from_git_scrubs_private_names_and_handles_missing_git() {
    // Missing git / commit returns AREAS_UNAVAILABLE.
    let no_git = tempfile::tempdir().unwrap();
    assert_eq!(
        project_areas::build_project_areas_list(no_git.path(), None, 10, &[]),
        AREAS_UNAVAILABLE
    );
    assert_eq!(
        project_areas::build_project_areas_list(no_git.path(), Some("HEAD"), 10, &[]),
        AREAS_UNAVAILABLE
    );

    // Real git repo with build files, a private folder name, and truncation.
    let repo = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);

    for rel in [
        "crates/alpha/Cargo.toml",
        "crates/alpha/src/lib.rs",
        "crates/alpha/src/secret_filename.rs",
        "secret-client-folder/a.md",
        "secret-client-folder/b.md",
        "apps/web/package.json",
        "apps/web/index.ts",
        "docs/readme.md",
    ] {
        let full = repo.path().join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, "x\n").unwrap();
    }
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "init"]);
    let sha = run_git(&["rev-parse", "HEAD"]).trim().to_owned();

    let summary = project_areas::build_project_areas_list(
        repo.path(),
        Some(&sha),
        3,
        &["secret-client-folder".to_owned()],
    );
    // Top 3 areas include the private folder (2 files) which MUST be scrubbed to [REDACTED];
    // individual file names NEVER appear; truncation line names omitted count (`docs`).
    assert!(
        summary.contains("crates/alpha: 3 files [build]"),
        "{summary}"
    );
    assert!(summary.contains("apps/web: 2 files [build]"), "{summary}");
    assert!(summary.contains("[REDACTED]: 2 files"), "{summary}");
    assert!(!summary.contains("secret_filename.rs"), "{summary}");
    assert!(!summary.contains("secret-client-folder"), "{summary}");
    assert!(summary.contains("1 more area(s) left out"), "{summary}");
}
