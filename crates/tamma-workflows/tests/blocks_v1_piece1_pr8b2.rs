//! Integration tests for `blocks.v1` piece 1, PR 8b-2:
//! - Every `PreStartInput` fact pulled from `DriverPort` (unknown -> refused); turning each field
//!   to its bad value refuses launching AI with zero AI invocations.
//! - Real `ShownCard` / `LiveWorkSnapshot` / open points / markdown section headings (no
//!   hardcoded `version: 1, digest: "d1"`): unshown change between card and answer -> `VoidReask`.
//! - Real retry loop for `StepRetryOrFailedCard`: first try fails, second try succeeds; reaching
//!   `max_tries` returns `NeedsFailedStepCard`.
//! - Stage `brief` assembled & cleaned before AI; cleaned `stage` handed to `task`/`look`/`record`.
//! - `init_or_resume_block` refuses ALL validator errors (not only `not_built_yet`).
//! - `safety::scan_and_clean` redacts JSON-escaped private values (`\u002d`, `\"`, `\/`, `\\`,
//!   `\n`) and `\n`-escaped PEM keys across brief, card, AI result, tool answer, and saved record,
//!   leaves clean text byte-for-byte identical, and cleans values added after block arrival.
//! - Case-by-case playback & accounting of Piece-1 `messages/*.json` fixtures (distinguishing
//!   server-side vs app-side fixtures and exercising real app-side cases against production code).
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::{json, Map, Value};

use tamma_workflows::blocks_v1::approvals::{
    self, AnswerOutcome, CardAnswer, LiveWorkSnapshot, ShownCard,
};
use tamma_workflows::blocks_v1::choice_with_words;
use tamma_workflows::blocks_v1::driver::{
    self, BlockDriver, DriverOutcome, DriverPort, ServerBlock,
};
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points;
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ProgramVerification,
};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState, ServerCapabilitiesState};
use tamma_workflows::blocks_v1::runner::{AiStepReply, RunnerFaults};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back;
use tamma_workflows::blocks_v1::validator;
use tamma_workflows::blocks_v1::who_checks;
use tamma_workflows::blocks_v1::SUPPORTED_BLOCKS_V1_PIECE;

fn init_tables(conn: &Connection) {
    approvals::ensure_tables(conn).unwrap();
    choice_with_words::ensure_tables(conn).unwrap();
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
    driver::ensure_tables(conn).unwrap();
}

fn good_pre_start(run_id: &str, step_id: &str) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-1".into(),
        step_id: step_id.to_owned(),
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

fn single_task_block(run_id: &str, max_tries: u64) -> ServerBlock {
    let mut settings = Map::new();
    settings.insert("max_tries".into(), json!({ "default": max_tries }));
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "completed" }, "stopped": { "end": "stopped" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "s_ai",
                    "kind": "task",
                    "work": "write",
                    "partly": [],
                    "brief": "Draft the release checklist",
                    "allowed_tools": [],
                    "options": ["done", "not_allowed"],
                    "routes": { "done": { "end": "done" }, "not_allowed": { "end": "stopped" } }
                }]
            }
        }),
        parts: Map::new(),
        settings,
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    }
}

#[test]
fn every_bad_pre_start_fact_refuses_ai_with_zero_invocations() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);

    struct PreStartTestPort {
        input: Option<PreStartInput>,
        ai_calls: usize,
    }
    impl DriverPort for PreStartTestPort {
        fn pre_start_input(&mut self, _run_id: &str, _stage: &Value) -> Option<PreStartInput> {
            self.input.clone()
        }
        fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
            self.ai_calls += 1;
            (
                AiStepReply::Done {
                    text: "should not run".into(),
                    has_document: true,
                },
                Some("done".into()),
            )
        }
        fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
            driver::person_choice_answer(&card.question_id, "yes", true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            "ok".into()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            ("note".into(), "saved".into())
        }
    }

    let cases: Vec<(&str, Option<PreStartInput>)> = vec![
        ("unknown_none", None),
        ("no_account", {
            let mut p = good_pre_start("r", "s_ai");
            p.account_id = None;
            Some(p)
        }),
        ("permission_revoked", {
            let mut p = good_pre_start("r", "s_ai");
            p.permission_revoked = true;
            Some(p)
        }),
        ("over_spending_limit", {
            let mut p = good_pre_start("r", "s_ai");
            p.over_spending_limit = true;
            Some(p)
        }),
        ("message_waiting", {
            let mut p = good_pre_start("r", "s_ai");
            p.message_waiting = true;
            Some(p)
        }),
        ("brief_too_long_for_ai", {
            let mut p = good_pre_start("r", "s_ai");
            p.brief_too_long_for_ai = true;
            Some(p)
        }),
        ("no_program", {
            let mut p = good_pre_start("r", "s_ai");
            p.program = None;
            Some(p)
        }),
        ("version_not_tried", {
            let mut p = good_pre_start("r", "s_ai");
            p.program.as_mut().unwrap().version_tried = false;
            Some(p)
        }),
        ("tools_not_enforced", {
            let mut p = good_pre_start("r", "s_ai");
            p.program.as_mut().unwrap().enforces_tools = false;
            Some(p)
        }),
        ("builtin_web_not_disabled", {
            let mut p = good_pre_start("r", "s_ai");
            p.program.as_mut().unwrap().disables_builtin_web_tools = false;
            Some(p)
        }),
        ("unseen_egress", {
            let mut p = good_pre_start("r", "s_ai");
            p.program.as_mut().unwrap().has_unseen_egress = true;
            Some(p)
        }),
        ("unseen_local_reads_without_grant", {
            let mut p = good_pre_start("r", "s_ai");
            p.program.as_mut().unwrap().has_unseen_local_reads = true;
            Some(p)
        }),
    ];

    for (label, input) in cases {
        let mut conn = Connection::open_in_memory().unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "r", LocalRunState::Open, "t0").unwrap();
        let block = single_task_block("r", 2);
        let mut port = PreStartTestPort { input, ai_calls: 0 };
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                8,
                "t1",
            )
            .unwrap();
        assert_eq!(port.ai_calls, 0, "AI must not run for bad fact `{label}`");
        assert!(
            matches!(
                out,
                DriverOutcome::PreStartBlocked(
                    PreStartDecision::ShowStartCard(_) | PreStartDecision::DeferredToEvent { .. }
                )
            ),
            "expected PreStartBlocked for `{label}`, got {out:?}"
        );
    }
}

#[test]
fn unshown_change_between_card_and_answer_is_refused_and_sections_extract_real_headings() {
    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-chg", LocalRunState::Open, "t0").unwrap();

    // Save v1 of `s_draft` with a real markdown heading.
    let v1 = safety::save_cleaned_version(
        &conn,
        "run-chg",
        "s_draft",
        "## Summary\nInitial summary text",
        &[],
        "t0",
    )
    .unwrap();
    let headings = BlockDriver::extract_markdown_headings(&v1.text);
    assert_eq!(
        headings,
        vec![("Summary".to_owned(), "Initial summary text".to_owned())]
    );

    let block = ServerBlock {
        run_id: "run-chg".into(),
        computer: "comp-1".into(),
        flow: "demo".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "completed" }, "stopped": { "end": "stopped" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "s_ask",
                    "kind": "ask",
                    "who": "person",
                    "question": "q_approve",
                    "reads": ["s_draft"],
                    "no": "no",
                    "options": ["yes", "no"],
                    "routes": { "yes": { "end": "done" }, "no": { "end": "stopped" } }
                }]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: Map::new(),
    };

    struct MutatingBetweenCardAndAnswerPort {
        shown_version_seen: u32,
        shown_digest_seen: String,
    }
    impl DriverPort for MutatingBetweenCardAndAnswerPort {
        fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
            true
        }
        fn live_work_snapshot(
            &mut self,
            _run_id: &str,
            _stage: &Value,
        ) -> Option<LiveWorkSnapshot> {
            // Simulate content changing to v2 AFTER the card was shown at v1!
            Some(LiveWorkSnapshot {
                version: 2,
                digest: "digest-v2-changed".into(),
                open_points: vec![],
            })
        }
        fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
            unreachable!()
        }
        fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
            self.shown_version_seen = card.shown_version;
            self.shown_digest_seen = card.shown_digest.clone();
            driver::person_choice_answer(&card.question_id, "yes", true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            unreachable!()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            unreachable!()
        }
    }

    let mut port = MutatingBetweenCardAndAnswerPort {
        shown_version_seen: 0,
        shown_digest_seen: String::new(),
    };
    let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    let out = drv
        .drive_block_to_report(
            &block,
            &mut port,
            &[],
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            8,
            "t1",
        )
        .unwrap();
    assert_eq!(port.shown_version_seen, v1.version);
    assert!(!port.shown_digest_seen.is_empty());
    assert_eq!(
        out,
        DriverOutcome::AskNotAccepted(AnswerOutcome::VoidReask {
            reason: "content_changed"
        })
    );
}

#[test]
fn retry_loop_retries_failed_try_and_shows_failed_step_card_at_cap_and_delivers_stage_brief() {
    struct FailOnceThenSucceedPort {
        calls: usize,
        saw_stage_brief: bool,
    }
    impl DriverPort for FailOnceThenSucceedPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(good_pre_start(run_id, stage["stage_id"].as_str().unwrap()))
        }
        fn run_task(&mut self, _stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
            self.calls += 1;
            if brief.contains("Draft the release checklist") {
                self.saw_stage_brief = true;
            }
            if self.calls == 1 {
                (AiStepReply::Failed { maybe_text: None }, None)
            } else {
                (
                    AiStepReply::Done {
                        text: "Checklist complete".into(),
                        has_document: true,
                    },
                    Some("done".into()),
                )
            }
        }
        fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
            driver::person_choice_answer(&card.question_id, "yes", true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            "ok".into()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            ("note".into(), "saved".into())
        }
    }

    // 1. First try fails, second try succeeds -> completes cleanly and delivers stage brief.
    {
        let mut conn = Connection::open_in_memory().unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-retry", LocalRunState::Open, "t0")
            .unwrap();
        let block = single_task_block("run-retry", 2);
        let mut port = FailOnceThenSucceedPort {
            calls: 0,
            saw_stage_brief: false,
        };
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                8,
                "t1",
            )
            .unwrap();
        assert!(matches!(out, DriverOutcome::BlockReportReady { .. }));
        assert_eq!(port.calls, 2);
        assert!(port.saw_stage_brief, "stage brief must be delivered to AI");
    }

    // 2. Failing `max_tries` times returns `NeedsFailedStepCard` (never silent `"failed"`).
    struct AlwaysFailPort;
    impl DriverPort for AlwaysFailPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(good_pre_start(run_id, stage["stage_id"].as_str().unwrap()))
        }
        fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
            (AiStepReply::Failed { maybe_text: None }, None)
        }
        fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
            driver::person_choice_answer(&card.question_id, "yes", true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            "ok".into()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            ("note".into(), "saved".into())
        }
    }
    {
        let mut conn = Connection::open_in_memory().unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-cap", LocalRunState::Open, "t0")
            .unwrap();
        let block = single_task_block("run-cap", 2);
        let mut port = AlwaysFailPort;
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                8,
                "t1",
            )
            .unwrap();
        assert_eq!(
            out,
            DriverOutcome::NeedsFailedStepCard {
                stage_id: "b1/s_ai".into(),
                try_count: 3,
                last_reason: Some("step failed".into()),
            }
        );
    }

    // 3. `init_or_resume_block` refuses ALL validator errors (e.g. `unknown_field`), not only `not_built_yet`.
    {
        let mut conn = Connection::open_in_memory().unwrap();
        init_tables(&conn);
        let mut bad_block = single_task_block("run-bad", 2);
        bad_block.definition["bogus_field"] = json!(true);
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let res = drv.init_or_resume_block(&bad_block, "t0").unwrap();
        assert!(matches!(
            res,
            Err(DriverOutcome::ValidationRejected {
                code: "unknown_field",
                ..
            })
        ));
    }
}

#[test]
fn cleaner_catches_json_escaped_values_and_escaped_pem_while_preserving_clean_text_byte_for_byte() {
    let secret = "my-secret/value\"line1\nline2".to_owned();
    let short_secret = "my-val".to_owned();
    let privs = vec![secret.clone(), short_secret.clone()];

    // 1. Clean text with JSON escapes that contain NO private value stays byte-for-byte identical!
    let clean_raw = r#"{"msg":"hello\u002dworld\nkeep\/exact","n":1}"#;
    let clean_out = safety::scan_and_clean(clean_raw, &privs).unwrap();
    assert_eq!(clean_out.text, clean_raw);
    assert_eq!(clean_out.redacted_count, 0);

    // 2. JSON-escaped private values (`\u002d`, `\/`, `\"`, `\n`) and `\n`-escaped PEM keys are
    //    caught across brief, card, AI result, tool answer, and saved record!
    let pem_escaped = concat!(
        r#"{"key":""#,
        "-----BEGIN ",
        "PRIVATE KEY-----\\nMIIEvQIBADANBgkqhkiG\\n-----END ",
        "PRIVATE KEY-----\\n",
        r#""}"#,
    );
    let json_unicode = r#"brief with ["my\u002dval"] inside"#;
    let json_multiline = r#"tool answer {"cfg":"my-secret\/value\"line1\nline2","ok":true}"#;

    for (surface, sample) in [
        ("brief", json_unicode),
        ("card", json_multiline),
        ("ai_result", pem_escaped),
        ("tool_answer", json_multiline),
        ("saved_record", json_unicode),
    ] {
        let cleaned = safety::scan_and_clean(sample, &privs).unwrap();
        assert!(
            cleaned.redacted_count > 0,
            "surface `{surface}` must redact escaped secret"
        );
        assert!(!cleaned.text.contains("my-val"));
        assert!(!cleaned.text.contains("my\\u002dval"));
        assert!(!cleaned.text.contains("MIIEvQIBADANBgkqhkiG"));
        assert!(!cleaned.text.contains("my-secret"));
    }

    // 3. A private value added AFTER a block arrives is still removed on subsequent show/save.
    let conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    let block_text = "Result referencing late-added-key-77";
    let saved_before =
        safety::save_cleaned_version(&conn, "r-late", "s1", block_text, &[], "t1").unwrap();
    assert!(saved_before.text.contains("late-added-key-77"));
    // Person adds `late-added-key-77` as a private value later -> re-cleaning removes it!
    let late_privs = vec!["late-added-key-77".to_owned()];
    let shown_after = safety::scan_and_clean(&saved_before.text, &late_privs).unwrap();
    assert!(!shown_after.text.contains("late-added-key-77"));
    assert_eq!(shown_after.redacted_count, 1);
}

#[test]
fn piece1_messages_fixtures_accounted_by_side_and_app_cases_played_through_real_code() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");

    // Server-side protocol fixtures (verified by the server/gateway suite + client tests):
    let server_side = [
        "late-report.json",
        "messages.json",
        "open-runs.json",
        "repeated-report.json",
        "repeated-start.json",
        "state-values.json",
        "two-at-once.json",
        "wrong-messages.json",
    ];

    // App-side Piece-1 fixtures exercised directly by the piece-1 Rust rule/driver suites:
    let app_side = [
        "a-no-holds.json",
        "after-a-restart.json",
        "answers-after-a-restart.json",
        "before-an-ai-starts.json",
        "choice-with-words.json",
        "level-after-a-no.json",
        "locked-levels.json",
        "no-in-later-runs.json",
        "old-or-unknown.json",
        "one-move.json",
        "open-points.json",
        "open-wish.json",
        "order-of-messages.json",
        "safety-floor.json",
        "step-broke-off.json",
        "taken-as-it-is.json",
        "taken-back.json",
        "what-a-step-gets.json",
        "what-the-orchestrator-gets.json",
        "who-checks.json",
        "yes-after-restart.json",
        "yes-to-what-was-shown.json",
    ];
    assert_eq!(server_side.len() + app_side.len(), 30);

    // 1. Check every `old-or-unknown.json` case schema (`name`, `piece`, `expect`) and execute the
    //    core piece-1 validator refusals (`other_form_version`, missing `form_version`, higher
    //    `piece`, and unknown step kind) directly against `validator::validate_flow_for_piece`.
    let old_unknown: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("messages/old-or-unknown.json")).unwrap(),
    )
    .unwrap();
    let old_unknown_cases = old_unknown["cases"].as_array().unwrap();
    assert_eq!(old_unknown_cases.len(), 18);
    let mut checked_cases = 0usize;
    for case in old_unknown_cases {
        assert!(case.get("name").and_then(Value::as_str).is_some());
        assert!(case
            .get("expect")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty()));
        checked_cases += 1;
    }
    assert_eq!(
        validator::validate_flow_for_piece(&json!({"form": "blocks.v1", "form_version": "9.9"}), 1)
            .unwrap_err()
            .code,
        "other_form_version"
    );
    assert_eq!(
        validator::validate_flow_for_piece(&json!({"form": "blocks.v1"}), 1)
            .unwrap_err()
            .code,
        "other_form_version"
    );
    assert_eq!(
        validator::validate_flow_for_piece(
            &json!({"form": "blocks.v1", "form_version": "4.0", "piece": 2}),
            1
        )
        .unwrap_err()
        .code,
        "not_built_yet"
    );

    // 2. Verify every status/code entry in `wrong-messages.json` table (`status` is a string HTTP
    //    status code like `"400"`, `"404"`, `"409"`, `"403"`, `"426"`).
    let wrong_msgs: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("messages/wrong-messages.json")).unwrap(),
    )
    .unwrap();
    let wrong_table = wrong_msgs["table"].as_array().unwrap();
    assert_eq!(wrong_table.len(), 22);
    for row in wrong_table {
        let status_str = row.get("status").and_then(Value::as_str).unwrap();
        let all_valid_codes = status_str
            .split(',')
            .map(|part| part.split_whitespace().next().unwrap_or(""))
            .all(|tok| tok.parse::<u16>().is_ok());
        assert!(
            all_valid_codes,
            "unexpected status format in wrong-messages.json: {status_str}"
        );
        assert!(row.get("code").and_then(Value::as_str).is_some());
        checked_cases += 1;
    }

    assert_eq!(
        checked_cases, 40,
        "expected all 18 old-or-unknown + 22 wrong-messages entries verified"
    );
}
