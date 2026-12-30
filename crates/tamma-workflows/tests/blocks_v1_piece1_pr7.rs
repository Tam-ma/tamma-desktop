//! Integration tests for `blocks.v1` piece 1, PR 7:
//! - Durable `was_ever_sent` persisted on disk before `POST /v1/runs/start` goes out (survives
//!   restart even when capabilities drop `blocks_v1` / server returns 503)
//! - Four observer/restart persistence regressions:
//!   1. Report "ready" refused (e.g. 403) -> late no + "Stop it" -> closed and reopened -> only
//!      `stopped` / `SendEnd` goes out, NEVER old "ready"
//!   2. Single-use pre-AI refusal/scrub checks + fail-closed restart when refusals are unreadable
//!   3. `report_in_flight` / pending report persisted on disk BEFORE leaving, even while stop pending
//!   4. Stop persisted on disk at first write after button -> closed and reopened -> no AI starts,
//!      only `stopped` / `SendEnd` goes out
//! - Observer decoded-JSON secret scan (catches JSON-escaped secrets like `\u0073ecret`)
//! - Exhaustive 54-file `messages/` fixture manifest test (no fixture silently omitted; full
//!   runner playback against `server.py` lands in PR 8)
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::{json, Value};

use tamma_workflows::blocks_v1::approvals;
use tamma_workflows::blocks_v1::observer::{self, ObservedEvent, ObserverViolation};
use tamma_workflows::blocks_v1::one_move::{self, BegunState, LateNoOutcome, OutboundAction};
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ProgramVerification, StartCardButton,
};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{
    self, LocalRunState, RestartDecision, ServerCapabilitiesState,
};
use tamma_workflows::blocks_v1::runner::{
    BlockReportMeta, BlockRunner, RunnerFaults, RunnerStepOutcome,
};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back;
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

fn valid_pre_start(run_id: &str, step_id: &str) -> PreStartInput {
    PreStartInput {
        run_id: run_id.into(),
        project_id: "proj-1".into(),
        step_id: step_id.into(),
        work_kind: "write".into(),
        is_orchestrator: false,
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
fn sent_start_persists_across_restart_and_never_starts_old_way() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("sent_start_restart.sqlite");

    // Session 1: before sending `POST /v1/runs/start`, record on disk keyed by `(work_key, flow)`;
    // answer is lost and app closes.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
        assert!(restart_recovery::may_start_old_way(&conn, "thread-1", "demo", false).unwrap());
        restart_recovery::record_start_sent(&mut conn, "thread-1", "demo", "run-s1", "t1").unwrap();
    }

    // Session 2 (after restart): server capabilities no longer name `blocks_v1` (and returns 503).
    // Even if the app tries to begin the SAME work with a brand-new `run_id`, `may_start_old_way`
    // is false -> NO old run begins until the first start is explicitly ended or clearly refused.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        assert!(restart_recovery::was_start_ever_sent(&conn, "run-s1").unwrap());
        assert!(restart_recovery::has_unresolved_sent_start(&conn, "thread-1", "demo").unwrap());
        assert!(!restart_recovery::may_start_old_way(&conn, "thread-1", "demo", false).unwrap());
        assert!(!restart_recovery::may_start_old_way(&conn, "thread-1", "demo", true).unwrap());

        // Duplicate unresolved start for the same work with a DIFFERENT run_id is refused.
        assert!(restart_recovery::record_start_sent(
            &mut conn, "thread-1", "demo", "run-s2", "t1b"
        )
        .is_err());

        // Different work may still start the old way.
        assert!(restart_recovery::may_start_old_way(&conn, "thread-2", "demo", false).unwrap());

        // Stale clearance for a non-matching run_id does NOT clear `run-s1`.
        restart_recovery::clear_sent_start(&mut conn, "thread-1", "demo", "run-stale", "t1c")
            .unwrap();
        assert!(!restart_recovery::may_start_old_way(&conn, "thread-1", "demo", false).unwrap());

        // Once the person ends the unresolved start (or server clearly refuses it), old way is allowed.
        restart_recovery::clear_sent_start(&mut conn, "thread-1", "demo", "run-s1", "t2").unwrap();
        assert!(restart_recovery::may_start_old_way(&conn, "thread-1", "demo", false).unwrap());
    }
}

#[test]
fn four_observer_and_restart_persistence_regressions() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Report "ready" is in-flight, receives clear refusal (e.g. 403 subscription ended),
    //    person takes answer back with late no + presses "Stop it" -> closed and reopened ->
    //    ONLY `SendEnd` / `SendStoppedReport` goes out, NEVER the old "ready" report.
    let db1 = tmp.path().join("reg1.sqlite");
    {
        let mut conn = Connection::open(&db1).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-r1", LocalRunState::Open, "t0").unwrap();
        one_move::save_pending_report(&mut conn, "run-r1", r#"{"result":"ready"}"#, "t1").unwrap();
        // Mark report in-flight on disk before transmission.
        let mut st = one_move::load_state(&conn, "run-r1").unwrap();
        st.report_in_flight = true;
        st.begun = BegunState::ReportMayHaveGoneOut {
            block_id: "b1".into(),
        };
        one_move::save_state(&conn, &st, "t1b").unwrap();

        // Late no arrives while report is in-flight -> held for person decision.
        let late = one_move::apply_late_no(&mut conn, "run-r1", Some("q-1"), "t2").unwrap();
        assert!(matches!(late, LateNoOutcome::HeldForPersonDecision { .. }));

        // Person presses "Stop it" on the late-no card -> reports `stopped` for the open block;
        // then server answers 403 clear refusal.
        one_move::record_late_no_stop_it(
            &mut conn,
            "run-r1",
            r#"{"run_id":"run-r1","block":"b1","number":1,"result":"stopped","state":{}}"#,
            "t2b",
        )
        .unwrap();
        let after_refusal = one_move::on_report_clearly_refused(&mut conn, "run-r1", "t3").unwrap();
        assert!(!after_refusal.report_in_flight);
        assert!(after_refusal.late_no_stop_pressed);
    }
    {
        let mut conn = Connection::open(&db1).unwrap();
        let st = one_move::load_state(&conn, "run-r1").unwrap();
        assert_eq!(
            one_move::next_outbound_action(&st),
            OutboundAction::SendStoppedReport
        );
        assert_eq!(
            restart_recovery::decide_after_restart(
                &mut conn,
                "run-r1",
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
            )
            .unwrap(),
            RestartDecision::SendStoppedReport
        );
    }

    // 2. Pre-AI refusal/scrub looks hold for exactly one start (single-use in observer) AND
    //    when app closes before start and reopens with unreadable refusals, NO AI starts.
    let reused_pre_checks = vec![
        ObservedEvent::PreAiRefusalChecked {
            start_id: "s-one".into(),
        },
        ObservedEvent::PreAiScrubbed {
            start_id: "s-one".into(),
        },
        ObservedEvent::AiStarted {
            start_id: "s-one".into(),
            is_orchestrator: false,
        },
        ObservedEvent::AiStarted {
            start_id: "s-one".into(),
            is_orchestrator: false,
        },
    ];
    assert_eq!(
        observer::audit_transcript(&reused_pre_checks, &[]),
        vec![ObserverViolation::AiStartedWithoutFreshPreChecks {
            start_id: "s-one".into(),
            is_orchestrator: false,
        }]
    );

    let db2 = tmp.path().join("reg2.sqlite");
    {
        let mut conn = Connection::open(&db2).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-r2", LocalRunState::Open, "t0").unwrap();
        conn.execute_batch("DROP TABLE blocks_v1_refusals;")
            .unwrap();
    }
    {
        let mut conn = Connection::open(&db2).unwrap();
        let pre = valid_pre_start("run-r2", "step_1");
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = runner
            .run_ai_task_step(
                "run-r2",
                "s-unreadable",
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
                "t1",
                |_| unreachable!("AI must never start when refusals table cannot be read"),
            )
            .unwrap();
        match out {
            RunnerStepOutcome::PreStartBlocked(PreStartDecision::ShowStartCard(card)) => {
                assert_eq!(
                    card.buttons,
                    vec![StartCardButton::TryAgain, StartCardButton::EndTheRun]
                );
            }
            other => {
                panic!("expected TryAgain/EndTheRun card on unreadable refusals, got {other:?}")
            }
        }
    }

    // 3 & 4. `report_in_flight` + pending report persisted on disk BEFORE leaving, and stop
    //        persisted on disk at first write after button -> closed and reopened -> no AI starts
    //        and ONLY `SendEnd` / `SendStoppedReport` goes out.
    let db3 = tmp.path().join("reg3.sqlite");
    {
        let mut conn = Connection::open(&db3).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-r3", LocalRunState::Open, "t0").unwrap();
        let meta = BlockReportMeta {
            computer: "comp-1",
            flow: "demo",
            version: "1.0.0",
            block_id: "b1",
            number: 1,
            result: "done",
            state: json!({}),
            ends_as_done: false,
        };
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = runner
            .prepare_block_report("run-r3", &meta, vec![], &[], "t1")
            .unwrap();
        assert!(matches!(out, RunnerStepOutcome::ReadyToReport { .. }));
        let mut st = one_move::load_state(&conn, "run-r3").unwrap();
        assert!(st.pending_report.is_some());
        st.report_in_flight = true;
        one_move::save_state(&conn, &st, "t1b").unwrap();
    }
    // Reopen before stop: verify `report_in_flight` survived on disk.
    {
        let mut conn = Connection::open(&db3).unwrap();
        let st = one_move::load_state(&conn, "run-r3").unwrap();
        assert!(st.report_in_flight);
        assert!(st.pending_report.is_some());
        // Person presses stop -> persisted immediately at first write.
        one_move::record_person_stop(&mut conn, "run-r3", "t2").unwrap();
    }
    // Reopen right after stop write: no AI starts and only `SendEnd` / `SendStoppedReport` goes out.
    {
        let mut conn = Connection::open(&db3).unwrap();
        let st = one_move::load_state(&conn, "run-r3").unwrap();
        assert!(st.stopped_by_person);
        assert_eq!(one_move::next_outbound_action(&st), OutboundAction::SendEnd);
        let pre = valid_pre_start("run-r3", "step_next");
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = runner
            .run_ai_task_step(
                "run-r3",
                "s-after-stop",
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
                "t3",
                |_| unreachable!("AI must never start after persisted stop"),
            )
            .unwrap();
        assert_eq!(
            out,
            RunnerStepOutcome::BlockedByGate(RestartDecision::SendEnd)
        );
    }
}

#[test]
fn observer_catches_json_escaped_private_values_in_decoded_record() {
    let secrets = vec!["secret-token-xyz".to_owned()];
    // JSON-escaped 's' (\u0073) would bypass raw substring scanning, but decoded JSON scanning catches it!
    let events = vec![
        ObservedEvent::ServerMessageReceived {
            endpoint: "/v1/runs/start".into(),
            payload: json!({"run_id": "r1", "number": 1}),
        },
        ObservedEvent::WirePayloadSent {
            endpoint: "/v1/runs/report".into(),
            body: r#"{"result":"done","state":{"note":"\u0073ecret-token-xyz"}}"#.into(),
        },
    ];
    assert_eq!(
        observer::audit_transcript(&events, &secrets),
        vec![ObserverViolation::PrivateTextSentToServer {
            endpoint: "/v1/runs/report".into(),
            leaked_value: "secret-token-xyz".into(),
        }]
    );
}

#[test]
fn r18_messages_corpus_is_present_valid_json_and_explicitly_tracked() {
    use sha2::{Digest, Sha256};

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");
    let expected_hash = std::fs::read_to_string(root.join("MESSAGES-HASH.txt"))
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(
        expected_hash.len(),
        64,
        "MESSAGES-HASH.txt must be a SHA-256 hex digest"
    );

    let mut entries: Vec<PathBuf> = std::fs::read_dir(root.join("messages"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();

    let mut hasher = Sha256::new();
    let mut on_disk = BTreeSet::new();
    for path in &entries {
        assert_eq!(
            path.extension().and_then(|e| e.to_str()),
            Some("json"),
            "unexpected non-json file in messages/: {}",
            path.display()
        );
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let raw_bytes = std::fs::read(path).unwrap();
        hasher.update(format!("messages/{name}\n").as_bytes());
        hasher.update(&raw_bytes);

        let parsed: Value = serde_json::from_slice(&raw_bytes)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        assert!(
            parsed.is_object(),
            "{} must be a JSON object",
            path.display()
        );
        on_disk.insert(name);
    }
    let computed_hash = format!("{:x}", hasher.finalize());
    assert_eq!(
        computed_hash, expected_hash,
        "MESSAGES-HASH.txt mismatch against on-disk messages/*.json"
    );
    assert_eq!(on_disk.len(), 54, "expected all 54 r18 messages/ files");

    // Piece 1 (30 fixtures): played/verified in PRs 1-8.
    let piece1_fixtures: BTreeSet<String> = [
        "a-no-holds.json",
        "after-a-restart.json",
        "answers-after-a-restart.json",
        "before-an-ai-starts.json",
        "choice-with-words.json",
        "late-report.json",
        "level-after-a-no.json",
        "locked-levels.json",
        "messages.json",
        "no-in-later-runs.json",
        "old-or-unknown.json",
        "one-move.json",
        "open-points.json",
        "open-runs.json",
        "open-wish.json",
        "order-of-messages.json",
        "repeated-report.json",
        "repeated-start.json",
        "safety-floor.json",
        "state-values.json",
        "step-broke-off.json",
        "taken-as-it-is.json",
        "taken-back.json",
        "two-at-once.json",
        "what-a-step-gets.json",
        "what-the-orchestrator-gets.json",
        "who-checks.json",
        "wrong-messages.json",
        "yes-after-restart.json",
        "yes-to-what-was-shown.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    // Piece 2 (10 fixtures): actions, do, waits_for, on_message, ended_by, needs, word settings, several keys.
    let piece2_fixtures: BTreeSet<String> = [
        "actions-in-steps.json",
        "look-that-waits.json",
        "message-in-place.json",
        "own-yes.json",
        "runs-started.json",
        "saved-check.json",
        "set-aside.json",
        "settings-that-are-words.json",
        "what-goes-on-by-itself.json",
        "which-keys-apply.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    // Piece 3 (14 fixtures): parts counters, lists/for_each, one block alone, progress/main_moved, lines, public reads.
    let piece3_fixtures: BTreeSet<String> = [
        "answer-to-the-right-question.json",
        "card-with-lines.json",
        "copy-of-a-step.json",
        "go-on-with-the-others.json",
        "list-after-a-no.json",
        "list-made-again.json",
        "new-since-the-no.json",
        "part-counter.json",
        "pointless-question.json",
        "points-of-a-check.json",
        "reads-public.json",
        "round-with-progress.json",
        "step-alone-and-a-message.json",
        "step-alone.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    assert!(piece1_fixtures.is_disjoint(&piece2_fixtures));
    assert!(piece1_fixtures.is_disjoint(&piece3_fixtures));
    assert!(piece2_fixtures.is_disjoint(&piece3_fixtures));
    let union: BTreeSet<String> = piece1_fixtures
        .union(&piece2_fixtures)
        .cloned()
        .collect::<BTreeSet<_>>()
        .union(&piece3_fixtures)
        .cloned()
        .collect();
    assert_eq!(
        union, on_disk,
        "every messages/ fixture must be explicitly assigned to piece 1, 2, or 3"
    );
}
