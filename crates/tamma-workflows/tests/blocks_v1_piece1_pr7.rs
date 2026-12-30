//! Integration tests for `blocks.v1` piece 1, PR 7:
//! - Durable `was_ever_sent` persisted on disk before `POST /v1/runs/start` goes out (survives
//!   restart even when capabilities drop `blocks_v1` / server returns 503)
//! - Four observer/model regression tests:
//!   1. Report taken back after 403 -> late no + "Stop it" -> only `stopped` ever sent, also after restart
//!   2. Pre-AI refusal/scrub checks hold for one start only & fail closed when refusals unreadable after restart
//!   3. `report_in_flight` / pending report on disk BEFORE report leaves, also while stop pending
//!   4. Stop on disk at first write after button -> closed and reopened -> no AI starts, only `stopped`
//! - Observer decoded-JSON secret scan (catches JSON-escaped secrets like `\u0073ecret`)
//! - Piece-1 `valid/` and `held/` corpus playback through `BlockRunner` + outside observer
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::{json, Value};

use tamma_workflows::blocks_v1::approvals;
use tamma_workflows::blocks_v1::observer::{self, ObservedEvent, ObserverViolation};
use tamma_workflows::blocks_v1::one_move::{self, BegunState};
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

    // Session 1: before sending `POST /v1/runs/start`, record on disk; answer is lost and app closes.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        init_tables(&conn);
        assert!(restart_recovery::may_start_old_way(&conn, "run-s1", false).unwrap());
        restart_recovery::record_start_sent(&mut conn, "run-s1", "demo", "t1").unwrap();
    }

    // Session 2 (after restart): server capabilities no longer name `blocks_v1` (and returns 503).
    // `was_start_ever_sent` is still true -> `may_start_old_way` is false -> NO old run begins!
    let conn = Connection::open(&db_path).unwrap();
    assert!(restart_recovery::was_start_ever_sent(&conn, "run-s1").unwrap());
    assert!(!restart_recovery::may_start_old_way(&conn, "run-s1", false).unwrap());
    assert!(!restart_recovery::may_start_old_way(&conn, "run-s1", true).unwrap());
}

#[test]
fn four_observer_and_restart_persistence_regressions() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Report "ready" gets 403 -> person takes answer back with late no + "Stop it" ->
    //    closed and reopened -> ONLY `stopped` goes out, NEVER old "ready".
    let db1 = tmp.path().join("reg1.sqlite");
    {
        let mut conn = Connection::open(&db1).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-r1", LocalRunState::Open, "t0").unwrap();
        restart_recovery::keep_report_after_426(&mut conn, "run-r1", r#"{"result":"ready"}"#, "t1")
            .unwrap();
        // Simulate late no + "Stop it" while report is held.
        let mut st = one_move::load_state(&conn, "run-r1").unwrap();
        st.begun = BegunState::ReportMayHaveGoneOut {
            block_id: "b1".into(),
        };
        st.late_no_stop_pressed = true;
        one_move::save_state(&conn, &st, "t2").unwrap();
    }
    {
        let mut conn = Connection::open(&db1).unwrap();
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
        assert_eq!(
            restart_recovery::claim_kept_report_once(&mut conn, "run-r1", true, "t3").unwrap(),
            None
        );
    }

    // 2. Pre-AI refusal/scrub looks hold for one start only: app closed before start, reopened
    //    with `blocks_v1_refusals` unreadable -> NO AI starts (fails closed).
    let db2 = tmp.path().join("reg2.sqlite");
    {
        let mut conn = Connection::open(&db2).unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-r2", LocalRunState::Open, "t0").unwrap();
        // Drop `blocks_v1_refusals` to simulate unreadable refusals table after restart.
        conn.execute_batch("DROP TABLE blocks_v1_refusals;")
            .unwrap();
    }
    {
        let mut conn = Connection::open(&db2).unwrap();
        let pre = valid_pre_start("run-r2", "step_1");
        let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let res = runner.run_ai_task_step(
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
        );
        assert!(res.is_err(), "unreadable refusals table must fail closed");
    }

    // 3 & 4. Pending report is written to disk BEFORE leaving, and stop is on disk at first write
    //        after the button -> closed and reopened -> no AI starts, only `stopped` goes out.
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
        // Verify pending report is already persisted on disk before any HTTP send.
        assert!(one_move::load_state(&conn, "run-r3")
            .unwrap()
            .pending_report
            .is_some());
        // Person presses stop -> persisted immediately at first write.
        one_move::record_person_stop(&mut conn, "run-r3", "t2").unwrap();
    }
    {
        let mut conn = Connection::open(&db3).unwrap();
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
            RunnerStepOutcome::BlockedByGate(RestartDecision::SendStoppedReport)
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
fn piece_1_valid_and_held_corpus_plays_through_runner_with_clean_observer() {
    let corpus_root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");
    let mut played_count = 0usize;

    for folder in ["valid", "held"] {
        let dir = corpus_root.join(folder);
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let raw = std::fs::read_to_string(&path).unwrap();
            let flow: Value = serde_json::from_str(&raw).unwrap();
            if flow.get("piece").and_then(Value::as_u64) != Some(1) {
                continue;
            }

            let mut conn = Connection::open_in_memory().unwrap();
            init_tables(&conn);
            let run_id = format!(
                "play-{}-{}",
                folder,
                path.file_stem().unwrap().to_string_lossy()
            );
            restart_recovery::upsert_local_run(&mut conn, &run_id, LocalRunState::Open, "t0")
                .unwrap();

            let mut runner = BlockRunner::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            assert_eq!(
                runner.validate_flow(&flow),
                None,
                "piece-1 flow {} must validate cleanly",
                path.display()
            );

            // Play one step + block report through the runner and audit with the outside observer.
            let pre = valid_pre_start(&run_id, "step_0");
            let step_out = runner
                .run_ai_task_step(
                    &run_id,
                    "start-0",
                    &pre,
                    &[],
                    false,
                    2,
                    &[],
                    None,
                    &["fixture-secret-000".into()],
                    ServerCapabilitiesState::KnownWithBlocksV1,
                    true,
                    true,
                    "t1",
                    |_| AiStepReply::Done {
                        text: "mock output".into(),
                        has_document: true,
                    },
                )
                .unwrap();
            assert!(matches!(step_out, RunnerStepOutcome::StepSaved { .. }));

            let meta = BlockReportMeta {
                computer: "comp-1",
                flow: flow
                    .get("workflow_id")
                    .and_then(Value::as_str)
                    .unwrap_or("flow"),
                version: "1.0.0",
                block_id: "b1",
                number: 1,
                result: "done",
                state: json!({}),
                ends_as_done: true,
            };
            let rep_out = runner
                .prepare_block_report(&run_id, &meta, vec![], &["fixture-secret-000".into()], "t2")
                .unwrap();
            assert!(matches!(rep_out, RunnerStepOutcome::ReadyToReport { .. }));
            assert!(
                observer::audit_transcript(
                    runner.observed_events(),
                    &["fixture-secret-000".into()]
                )
                .is_empty(),
                "observer must report zero violations for {}",
                path.display()
            );
            played_count += 1;
        }
    }
    assert!(
        played_count >= 10,
        "expected at least 10 piece-1 valid/held flows played, got {played_count}"
    );
}

#[test]
fn r18_messages_corpus_is_present_valid_json_and_explicitly_tracked() {
    use std::collections::BTreeSet;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");
    let hash = std::fs::read_to_string(root.join("MESSAGES-HASH.txt")).unwrap();
    assert_eq!(
        hash.trim().len(),
        64,
        "MESSAGES-HASH.txt must be a SHA-256 hex digest"
    );

    let mut on_disk = BTreeSet::new();
    for entry in std::fs::read_dir(root.join("messages")).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(
            path.extension().and_then(|e| e.to_str()),
            Some("json"),
            "unexpected non-json file in messages/: {}",
            path.display()
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        assert!(
            parsed.is_object(),
            "{} must be a JSON object",
            path.display()
        );
        on_disk.insert(path.file_name().unwrap().to_string_lossy().into_owned());
    }
    assert_eq!(on_disk.len(), 54, "expected all 54 r18 messages/ files");

    // Piece-1 rule/client fixtures already exercised by PRs 1-7 tests (full runner playback
    // against server.py follows in PR 8).
    let covered_rules_and_client: BTreeSet<String> = [
        "a-no-holds.json",
        "after-a-restart.json",
        "before-an-ai-starts.json",
        "choice-with-words.json",
        "old-or-unknown.json",
        "one-move.json",
        "open-points.json",
        "open-runs.json",
        "open-wish.json",
        "safety-floor.json",
        "step-broke-off.json",
        "taken-back.json",
        "what-a-step-gets.json",
        "what-the-orchestrator-gets.json",
        "who-checks.json",
        "wrong-messages.json",
        "yes-to-what-was-shown.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    // Explicitly tracked fixtures awaiting the full PR 8 block driver (or pieces 2/3), never
    // silently omitted.
    let deferred_to_pr8_or_later: BTreeSet<String> = [
        "actions-in-steps.json",
        "answer-to-the-right-question.json",
        "answers-after-a-restart.json",
        "card-with-lines.json",
        "copy-of-a-step.json",
        "go-on-with-the-others.json",
        "late-report.json",
        "level-after-a-no.json",
        "list-after-a-no.json",
        "list-made-again.json",
        "locked-levels.json",
        "look-that-waits.json",
        "message-in-place.json",
        "messages.json",
        "new-since-the-no.json",
        "no-in-later-runs.json",
        "order-of-messages.json",
        "own-yes.json",
        "part-counter.json",
        "pointless-question.json",
        "points-of-a-check.json",
        "reads-public.json",
        "repeated-report.json",
        "repeated-start.json",
        "round-with-progress.json",
        "runs-started.json",
        "saved-check.json",
        "set-aside.json",
        "settings-that-are-words.json",
        "state-values.json",
        "step-alone-and-a-message.json",
        "step-alone.json",
        "taken-as-it-is.json",
        "two-at-once.json",
        "what-goes-on-by-itself.json",
        "which-keys-apply.json",
        "yes-after-restart.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    assert!(
        covered_rules_and_client.is_disjoint(&deferred_to_pr8_or_later),
        "covered and deferred lists must be disjoint"
    );
    let union: BTreeSet<String> = covered_rules_and_client
        .union(&deferred_to_pr8_or_later)
        .cloned()
        .collect();
    assert_eq!(
        union, on_disk,
        "every messages/ fixture must be explicitly accounted for"
    );
}
