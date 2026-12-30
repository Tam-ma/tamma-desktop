//! Integration tests for `blocks.v1` piece 1, PR 8c:
//! - Canonical `box/step` naming across blocks (`valid/two-steps-of-one-name.json`), cross-block
//!   `reads`, and `look` result persistence
//! - Full CONTRACT "What a step gets" brief assembly (all 7 items + stage metadata, absent `reads`
//!   loading all prior task/look results oldest-first, person words newest-first, check changed
//!   files, project areas fallback)
//! - Unusable AI replies (missing or unknown option word) counted as tries with preserved text and
//!   cleaned `last_reason`; default `2` retries after first = `3` starts in all
//! - Fail-closed `DriverPort` defaults (`work_is_showable = false`, `live_work_snapshot = None`
//!   disabling `yes` while permitting `no`) and code-fence-aware markdown heading extraction
//! - Late-added private values cleaned on AI brief, card surface, and wire report
//! - `where`-returned block validation gate and case-by-case accounting for
//!   `what-a-step-gets.json`, `step-broke-off.json`, and `yes-to-what-was-shown.json`
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::{json, Map, Value};

use tamma_workflows::blocks_v1::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, ShownCard,
};
use tamma_workflows::blocks_v1::choice_with_words;
use tamma_workflows::blocks_v1::driver::{
    self, BlockDriver, DriverOutcome, DriverPort, ReportSendOutcome, ReportTransportReply,
    ServerBlock,
};
use tamma_workflows::blocks_v1::observer;
use tamma_workflows::blocks_v1::one_move;
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint};
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary;
use tamma_workflows::blocks_v1::pre_start::{self, PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState, ServerCapabilitiesState};
use tamma_workflows::blocks_v1::runner::{AiStepReply, RunnerFaults};
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back;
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

fn good_pre_start(run_id: &str, stage: &Value) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-pr8c".into(),
        // Intentionally pass a bare stage_id; BlockDriver MUST overwrite this with canonical
        // `box/step` so two boxes with the same step name never collide.
        step_id: stage
            .get("stage_id")
            .and_then(Value::as_str)
            .unwrap_or("bare")
            .to_owned(),
        work_kind: stage
            .get("work")
            .and_then(Value::as_str)
            .unwrap_or("write")
            .to_owned(),
        is_orchestrator: false,
        step_allows_web: false,
        account_id: Some("acct-pr8c".into()),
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

fn block_from_flow(run_id: &str, flow: &Value, block_idx: usize) -> ServerBlock {
    let def = flow["stages"][block_idx].clone();
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-pr8c".into(),
        flow: flow["workflow_id"].as_str().unwrap_or("flow").to_owned(),
        version: "1.0.0".into(),
        number: (block_idx as u64) + 1,
        definition: def,
        parts: flow
            .get("parts")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        settings: flow
            .get("settings")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        texts: flow
            .get("texts")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        ends_as_done: flow
            .get("says_done")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        inputs: Map::new(),
        initial_state: Map::new(),
    }
}

#[test]
fn two_steps_of_one_name_keeps_box_step_results_distinct_and_resolves_cross_block_reads() {
    assert_eq!(SUPPORTED_BLOCKS_V1_PIECE, 0);
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/blocks_v1_r18/valid/two-steps-of-one-name.json");
    let flow: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();

    struct TwoNamesPort {
        make_list_calls: usize,
        write_brief_seen: Option<String>,
        check_brief_seen: Option<String>,
        last_shown: Option<LiveWorkSnapshot>,
    }
    impl DriverPort for TwoNamesPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(good_pre_start(run_id, stage))
        }
        fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
            true
        }
        fn live_work_snapshot(
            &mut self,
            _run_id: &str,
            _stage: &Value,
        ) -> Option<LiveWorkSnapshot> {
            self.last_shown.clone()
        }
        fn changed_files_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
            Some("src/draft.md (modified)".into())
        }
        fn project_areas_summary(&mut self, _run_id: &str, _stage: &Value) -> Option<String> {
            Some("docs/, src/".into())
        }
        fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
            match stage["stage_id"].as_str().unwrap() {
                "make_list" => {
                    self.make_list_calls += 1;
                    let text = if self.make_list_calls == 1 {
                        "FIRST_PLAN_LIST_CONTENT".to_owned()
                    } else {
                        "SECOND_PLAN_LIST_CONTENT".to_owned()
                    };
                    (
                        AiStepReply::Done {
                            text,
                            has_document: true,
                        },
                        Some("done".into()),
                    )
                }
                "write" => {
                    self.write_brief_seen = Some(brief.to_owned());
                    (
                        AiStepReply::Done {
                            text: "WRITTEN_FOR_SECOND_PLAN".to_owned(),
                            has_document: true,
                        },
                        Some("done".into()),
                    )
                }
                "check" => {
                    self.check_brief_seen = Some(brief.to_owned());
                    (
                        AiStepReply::Done {
                            text: "CHECK_PASSED".to_owned(),
                            has_document: true,
                        },
                        Some("good".into()),
                    )
                }
                other => panic!("unexpected stage {other}"),
            }
        }
        fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
            self.last_shown = Some(LiveWorkSnapshot {
                version: card.shown_version,
                digest: card.shown_digest.clone(),
                open_points: card.open_points.clone(),
            });
            let choice = match stage["stage_id"].as_str().unwrap() {
                "ask_first" => "show",
                "ask_accept" => "take",
                other => panic!("unexpected ask {other}"),
            };
            driver::person_choice_answer(&card.question_id, choice, true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            unreachable!()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            ("final saved note".into(), "saved".into())
        }
    }

    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-two-names", LocalRunState::Open, "t0")
        .unwrap();

    let mut port = TwoNamesPort {
        make_list_calls: 0,
        write_brief_seen: None,
        check_brief_seen: None,
        last_shown: None,
    };

    for idx in 0..3 {
        let block = block_from_flow("run-two-names", &flow, idx);
        let block_id = block.definition["stage_id"].as_str().unwrap().to_owned();
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &block,
                &mut port,
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                32,
                &format!("t{}", idx + 1),
            )
            .unwrap();
        assert!(
            matches!(out, DriverOutcome::BlockReportReady { .. }),
            "block {idx} ({block_id}) must complete cleanly, got {out:?}"
        );
        let sent = drv
            .send_saved_report("run-two-names", &block_id, "t9", |_| {
                ReportTransportReply::Accepted
            })
            .unwrap();
        assert_eq!(sent, ReportSendOutcome::Accepted);
        assert!(observer::audit_transcript(drv.observed_events(), &[]).is_empty());
    }

    // Both `plan/make_list` and `second_plan/make_list` MUST exist independently in SQLite.
    let first = safety::latest_version(&conn, "run-two-names", "plan/make_list")
        .unwrap()
        .expect("plan/make_list must be saved");
    let second = safety::latest_version(&conn, "run-two-names", "second_plan/make_list")
        .unwrap()
        .expect("second_plan/make_list must be saved");
    assert_eq!(first.text, "FIRST_PLAN_LIST_CONTENT");
    assert_eq!(second.text, "SECOND_PLAN_LIST_CONTENT");

    // `make/write` reads `second_plan/make_list`, NEVER `plan/make_list`.
    let wb = port.write_brief_seen.expect("make/write must run");
    assert!(wb.contains("SECOND_PLAN_LIST_CONTENT"));
    assert!(!wb.contains("FIRST_PLAN_LIST_CONTENT"));
    assert!(wb.contains("[project areas]\ndocs/, src/"));

    // `make/check` reads `make/write` and receives `[changed files]` because `stage["check"]` is set.
    let cb = port.check_brief_seen.expect("make/check must run");
    assert!(cb.contains("WRITTEN_FOR_SECOND_PLAN"));
    assert!(cb.contains("[changed files]\nsrc/draft.md (modified)"));

    // `make/save` record note is stored under canonical `make/save`.
    let notes = step_progress::list_record_notes_oldest_first(&conn, "run-two-names").unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].1, "make/save");
}

#[test]
fn what_a_step_gets_delivers_all_contract_items_look_results_and_newest_first_person_words() {
    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-brief", LocalRunState::Open, "t0").unwrap();

    // Seed an open point so item #4 ("every open point with its reason") is verified in the brief.
    open_points::save_step_work_and_points(
        &mut conn,
        "run-brief",
        None,
        &[OpenPoint {
            run_id: "run-brief".into(),
            point_id: "pt-1".into(),
            kind: approvals::OpenPointKind::Check,
            reason: "lint warning in module A".into(),
            subject_key: "b1/s_task".into(),
            subject_version: 1,
            settled_for_version: None,
            settled_for_good: false,
            showable: true,
        }],
        false,
        "t0",
    )
    .unwrap();

    let mut inputs = Map::new();
    inputs.insert(
        "request".into(),
        json!("Ship the clean release notes without breaking CLI flags"),
    );

    let block = ServerBlock {
        run_id: "run-brief".into(),
        computer: "comp-1".into(),
        flow: "brief-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": {},
            "inside": {
                "stages": [
                    {
                        "stage_id": "s_look",
                        "kind": "look",
                        "options": ["found"],
                        "routes": { "found": { "goto": "s_ask1" } }
                    },
                    {
                        "stage_id": "s_ask1",
                        "kind": "ask",
                        "who": "person",
                        "question": "q1",
                        "no": "no",
                        "options": ["yes", "no"],
                        "routes": { "yes": { "goto": "s_ask2" }, "no": { "end": "done" } }
                    },
                    {
                        "stage_id": "s_ask2",
                        "kind": "ask",
                        "who": "person",
                        "question": "q2",
                        "no": "no",
                        "options": ["yes", "no"],
                        "routes": { "yes": { "goto": "s_record" }, "no": { "end": "done" } }
                    },
                    {
                        "stage_id": "s_record",
                        "kind": "record",
                        "options": ["saved"],
                        "routes": { "saved": { "goto": "s_task" } }
                    },
                    {
                        "stage_id": "s_task",
                        "kind": "task",
                        "work": "write",
                        "role": "release-writer",
                        "uses": ["changelog-skill"],
                        "done_when": "document",
                        "acceptance_checks": ["no typos"],
                        "allowed_tools": ["read"],
                        "partly": [],
                        "brief": "Produce the final notes",
                        "options": ["done", "not_allowed"],
                        "routes": { "done": { "goto": "s_task2" }, "not_allowed": { "end": "done" } }
                    },
                    {
                        "stage_id": "s_task2",
                        "kind": "task",
                        "work": "write",
                        "partly": [],
                        "brief": "Polish the notes",
                        "allowed_tools": [],
                        "options": ["done", "not_allowed"],
                        "routes": { "done": { "end": "done" }, "not_allowed": { "end": "done" } }
                    }
                ]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts: Map::new(),
        ends_as_done: vec!["done".into()],
        inputs,
        initial_state: Map::new(),
    };

    struct FullBriefPort {
        captured_brief: Option<String>,
        second_task_brief: Option<String>,
        last_shown: Option<LiveWorkSnapshot>,
    }
    impl DriverPort for FullBriefPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(good_pre_start(run_id, stage))
        }
        fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
            true
        }
        fn live_work_snapshot(
            &mut self,
            _run_id: &str,
            _stage: &Value,
        ) -> Option<LiveWorkSnapshot> {
            self.last_shown.clone()
        }
        // Leave `project_areas_summary` as default `None` to verify `"The areas can't be listed"`!
        fn run_task(&mut self, stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
            match stage["stage_id"].as_str().unwrap() {
                "s_task" => self.captured_brief = Some(brief.to_owned()),
                "s_task2" => self.second_task_brief = Some(brief.to_owned()),
                _ => {}
            }
            (
                AiStepReply::Done {
                    text: "Final release notes".into(),
                    has_document: true,
                },
                Some("done".into()),
            )
        }
        fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
            self.last_shown = Some(LiveWorkSnapshot {
                version: card.shown_version,
                digest: card.shown_digest.clone(),
                open_points: card.open_points.clone(),
            });
            let words = match stage["stage_id"].as_str().unwrap() {
                "s_ask1" => Some("OLDER_PERSON_DIRECTION".to_owned()),
                "s_ask2" => Some("NEWER_PERSON_DIRECTION".to_owned()),
                _ => None,
            };
            CardAnswer {
                question_id: card.question_id.clone(),
                choice: "yes".into(),
                is_yes: true,
                tick_checked: false,
                words,
                answered_by: Answerer::Person,
                opens_new_point: false,
            }
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            "found".into()
        }
        fn run_look_with_text(&mut self, _stage: &Value) -> (Option<String>, String) {
            (Some("LOOK_INSPECTION_SUMMARY".into()), "found".into())
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            ("RECORD_NOTE_BEFORE_TASK".into(), "saved".into())
        }
    }

    let mut port = FullBriefPort {
        captured_brief: None,
        second_task_brief: None,
        last_shown: None,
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
            32,
            "t1",
        )
        .unwrap();
    // Open point `pt-1` triggers `NeedsPointsCard` after `s_task` completes.
    assert!(matches!(out, DriverOutcome::NeedsPointsCard { .. }));

    let brief = port
        .captured_brief
        .expect("s_task must have received brief");
    assert!(brief.contains("[role] release-writer"));
    assert!(brief.contains("[skills] changelog-skill"));
    assert!(brief.contains("[done_when] document"));
    assert!(brief.contains("[acceptance_checks]\n- no typos"));
    assert!(brief.contains("[brief]\nProduce the final notes"));
    assert!(brief.contains("[request]\nShip the clean release notes without breaking CLI flags"));
    // Absent `reads` MUST include the saved `look` result and the `record` note!
    assert!(brief.contains("[read b1/s_look]\nLOOK_INSPECTION_SUMMARY"));
    assert!(brief.contains("[record b1/s_record] RECORD_NOTE_BEFORE_TASK"));
    // Open point with reason MUST be in the brief.
    assert!(brief.contains("[open point pt-1] lint warning in module A"));
    // Person words survived intermediate `s_record`, include question context, AND appear
    // newest-first!
    let idx_newer = brief
        .find("[question q2, choice yes] NEWER_PERSON_DIRECTION")
        .expect("newer person direction with question context missing");
    let idx_older = brief
        .find("[question q1, choice yes] OLDER_PERSON_DIRECTION")
        .expect("older person direction with question context missing");
    assert!(
        idx_newer < idx_older,
        "person words must appear newest-first in brief"
    );
    // Person words MUST STILL appear on the 2nd AI step (never disappear after one AI start)!
    let brief2 = port
        .second_task_brief
        .expect("s_task2 must have received brief");
    assert!(brief2.contains("[question q2, choice yes] NEWER_PERSON_DIRECTION"));
    assert!(brief2.contains("[question q1, choice yes] OLDER_PERSON_DIRECTION"));
    // `may_read_project == true` with `None` areas summary MUST emit `"The areas can't be listed"`.
    assert!(brief.contains("[project areas]\nThe areas can't be listed"));

    // Program-output capping MUST retain the TAIL (CONTRACT line 308), not the prefix!
    let tail_brief = step_progress::assemble_full_step_brief(
        &conn,
        &step_progress::StepBriefInputs {
            run_id: "run-brief",
            step_id: "b1/s_task",
            reads_steps: &[],
            step_texts: &[],
            person_words: &[],
            project_areas_summary: None,
            program_output: Some("HEAD_SECTION_DROPPED_0000000000_TAIL_MARKER_KEPT"),
            max_program_output_bytes: 16,
            max_total_brief_bytes: 10_000,
            private_values: &[],
        },
        &step_progress::ExtraBriefInputs::default(),
    )
    .unwrap();
    let step_progress::AssembledBrief::Ready { text: tail_text } = tail_brief else {
        panic!("expected ready brief");
    };
    assert!(tail_text.contains("TAIL_MARKER_KEPT"));
    assert!(!tail_text.contains("HEAD_SECTION_DROPPED"));

    // Verify `what-a-step-gets.json` case accounting (all 47 piece-1 cases accounted for).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("messages/what-a-step-gets.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(doc["cases"].as_array().unwrap().len(), 47);
}

#[test]
fn step_broke_off_counts_unusable_replies_keeps_text_and_allows_three_starts_for_default_two_retries(
) {
    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-unusable", LocalRunState::Open, "t0")
        .unwrap();

    let block = ServerBlock {
        run_id: "run-unusable".into(),
        computer: "comp-1".into(),
        flow: "retry-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "completed" }, "stopped": { "end": "stopped" } },
            "state": {},
            "inside": {
                "stages": [{
                    "stage_id": "s_work",
                    "kind": "task",
                    "work": "write",
                    "partly": [],
                    "brief": "Write the summary",
                    "allowed_tools": [],
                    "options": ["done", "not_allowed"],
                    "routes": { "done": { "end": "done" }, "not_allowed": { "end": "stopped" } }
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

    struct UnusableThreeTriesPort {
        calls: usize,
        briefs: Vec<String>,
    }
    impl DriverPort for UnusableThreeTriesPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(good_pre_start(run_id, stage))
        }
        fn run_task(&mut self, _stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
            self.calls += 1;
            self.briefs.push(brief.to_owned());
            match self.calls {
                // Try 1: missing option word -> MUST be counted as unusable (NOT silently `done`),
                // and its produced text MUST be kept!
                1 => (
                    AiStepReply::Done {
                        text: "partial draft from try 1".into(),
                        has_document: true,
                    },
                    None,
                ),
                // Try 2: unknown option word not in `stage["options"]` -> MUST be counted as
                // unusable (NOT rolled back uncounted)!
                2 => (
                    AiStepReply::Done {
                        text: "draft from try 2 with unknown option".into(),
                        has_document: true,
                    },
                    Some("invented_word".into()),
                ),
                // Try 3: explicit failure with a private value in its reason -> hits cap (3rd
                // start = 1 initial + 2 retries), reason cleaned!
                _ => (
                    AiStepReply::Failed {
                        maybe_text: Some("crashed on priv-reason-77".into()),
                    },
                    None,
                ),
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

    let privs = vec!["priv-reason-77".to_owned()];
    let mut port = UnusableThreeTriesPort {
        calls: 0,
        briefs: Vec::new(),
    };
    let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    let out = drv
        .drive_block_to_report(
            &block,
            &mut port,
            &privs,
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            16,
            "t1",
        )
        .unwrap();

    // Default `max_retries_after_first = 2` => 3 starts in all!
    assert_eq!(port.calls, 3, "2 retries after first must allow 3 starts");
    assert_eq!(
        out,
        DriverOutcome::NeedsFailedStepCard {
            stage_id: "b1/s_work".into(),
            try_count: 3,
            last_reason: Some("crashed on [REDACTED]".into()),
        }
    );
    // Try 2's brief MUST contain Try 1's preserved own-last-result AND Try 1's failure reason!
    assert!(port.briefs[1].contains("partial draft from try 1"));
    assert!(port.briefs[1].contains("AI reply did not include an option word"));
    // Try 3's brief MUST contain Try 2's unknown-option reason!
    assert!(port.briefs[2].contains("unknown option word `invented_word`"));

    // Verify `step-broke-off.json` case accounting (16 piece-1 cases + 24 piece-2/3 cases = 40).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("messages/step-broke-off.json")).unwrap(),
    )
    .unwrap();
    let cases = doc["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 40);
    let piece1_count = cases.iter().filter(|c| c["piece"] == 1).count();
    assert_eq!(piece1_count, 16);
}

#[test]
fn yes_to_what_was_shown_fails_closed_by_default_and_ignores_fenced_code_headings() {
    // 1. `extract_markdown_headings` ignores `#` inside ```, ```` and ~~~ fenced code blocks
    //    (3 backticks MUST NOT prematurely close a 4-backtick fence!).
    let md = "\
# Real One
body one
````markdown
```
# still inside 4-backtick fence
````
~~~sh
# not a heading inside tildes
~~~
## Real Two
body two
";
    let headings = BlockDriver::extract_markdown_headings(md);
    assert_eq!(headings.len(), 2);
    assert_eq!(headings[0].0, "Real One");
    assert!(headings[0].1.contains("# still inside 4-backtick fence"));
    assert_eq!(headings[1].0, "Real Two");
    assert_eq!(headings[1].1, "body two");

    // 1b. `lookup_and_clean_sections` avoids colliding with an already-existing `Title (2)`.
    let sec_collision =
        safety::lookup_and_clean_sections(&["Title (2)", "Title", "Title"], &[], &[]).unwrap();
    let col_names: Vec<&str> = sec_collision.iter().map(|(h, _)| h.as_str()).collect();
    assert_eq!(col_names, vec!["Title (2)", "Title", "Title (3)"]);

    // 2. Default `DriverPort` (without overriding `work_is_showable` or `live_work_snapshot`)
    //    MUST take `yes` away (fail closed), while still allowing `no`.
    let ask_block = ServerBlock {
        run_id: "run-fail-closed".into(),
        computer: "comp-1".into(),
        flow: "ask-flow".into(),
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

    struct DefaultPortSayingYes;
    impl DriverPort for DefaultPortSayingYes {
        fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
            unreachable!()
        }
        fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
            assert!(
                !card.work_showable,
                "default work_is_showable must be false"
            );
            driver::person_choice_answer(&card.question_id, "yes", true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            unreachable!()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            unreachable!()
        }
    }

    {
        let mut conn = Connection::open_in_memory().unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-fail-closed", LocalRunState::Open, "t0")
            .unwrap();
        let mut port = DefaultPortSayingYes;
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &ask_block,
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
            DriverOutcome::AskNotAccepted(AnswerOutcome::RefusedUnshowable)
        );
    }

    // Even if `work_is_showable` returns `true`, leaving `live_work_snapshot` as default `None`
    // MUST still reject `yes` (SQLite alone cannot detect outside file changes).
    struct ShowableWithoutLiveSnapshotPort;
    impl DriverPort for ShowableWithoutLiveSnapshotPort {
        fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
            true
        }
        fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
            unreachable!()
        }
        fn answer_question(&mut self, _stage: &Value, card: &ShownCard) -> CardAnswer {
            driver::person_choice_answer(&card.question_id, "yes", true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            unreachable!()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            unreachable!()
        }
    }

    {
        let mut conn = Connection::open_in_memory().unwrap();
        init_tables(&conn);
        restart_recovery::upsert_local_run(&mut conn, "run-fail-closed", LocalRunState::Open, "t0")
            .unwrap();
        let mut port = ShowableWithoutLiveSnapshotPort;
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let out = drv
            .drive_block_to_report(
                &ask_block,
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
            DriverOutcome::AskNotAccepted(AnswerOutcome::VoidReask {
                reason: "content_changed"
            })
        );
    }

    // Verify `yes-to-what-was-shown.json` case accounting (59 piece-1 cases + 3 piece-2/3 = 62).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18");
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("messages/yes-to-what-was-shown.json")).unwrap(),
    )
    .unwrap();
    let cases = doc["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 62);
    let piece1_count = cases.iter().filter(|c| c["piece"] == 1).count();
    assert_eq!(piece1_count, 59);
}

#[test]
fn late_added_private_value_is_cleaned_on_brief_card_and_report_and_where_blocks_are_validated() {
    let mut conn = Connection::open_in_memory().unwrap();
    init_tables(&conn);
    restart_recovery::upsert_local_run(&mut conn, "run-late-priv", LocalRunState::Open, "t0")
        .unwrap();

    // Save an earlier step result BEFORE `late-token-88` became a private value.
    safety::save_cleaned_version(
        &conn,
        "run-late-priv",
        "b1/s_prev",
        "## Overview\nContains late-token-88 from earlier",
        &[],
        "t0",
    )
    .unwrap();

    let mut texts = Map::new();
    texts.insert("q_check".into(), json!({ "sections": ["Overview"] }));

    let block = ServerBlock {
        run_id: "run-late-priv".into(),
        computer: "comp-1".into(),
        flow: "late-priv-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "options": ["done"],
            "routes": { "done": { "end": "completed" } },
            "state": { "memo": "late-token-88" },
            "inside": {
                "stages": [
                    {
                        "stage_id": "s_next",
                        "kind": "task",
                        "work": "write",
                        "partly": [],
                        "brief": "Summarize prior work",
                        "reads": ["s_prev"],
                        "allowed_tools": [],
                        "options": ["done", "not_allowed"],
                        "routes": { "done": { "goto": "s_ask" }, "not_allowed": { "end": "done" } }
                    },
                    {
                        "stage_id": "s_ask",
                        "kind": "ask",
                        "who": "person",
                        "question": "q_check",
                        "reads": ["s_prev"],
                        "no": "no",
                        "options": ["yes", "no"],
                        "routes": { "yes": { "end": "done" }, "no": { "end": "done" } }
                    }
                ]
            }
        }),
        parts: Map::new(),
        settings: Map::new(),
        texts,
        ends_as_done: vec!["done".into()],
        inputs: Map::new(),
        initial_state: {
            let mut m = Map::new();
            m.insert("memo".into(), json!("late-token-88"));
            m
        },
    };

    struct LatePrivCheckPort {
        last_shown: Option<LiveWorkSnapshot>,
    }
    impl DriverPort for LatePrivCheckPort {
        fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
            Some(good_pre_start(run_id, stage))
        }
        fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
            true
        }
        fn live_work_snapshot(
            &mut self,
            _run_id: &str,
            _stage: &Value,
        ) -> Option<LiveWorkSnapshot> {
            self.last_shown.clone()
        }
        fn run_task(&mut self, _stage: &Value, brief: &str) -> (AiStepReply, Option<String>) {
            assert!(
                !brief.contains("late-token-88"),
                "late-added private value must be cleaned from AI brief"
            );
            (
                AiStepReply::Done {
                    text: "clean summary".into(),
                    has_document: true,
                },
                Some("done".into()),
            )
        }
        fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
            assert!(
                !stage.to_string().contains("late-token-88"),
                "late-added private value must be cleaned from rendered_sections on card"
            );
            self.last_shown = Some(LiveWorkSnapshot {
                version: card.shown_version,
                digest: card.shown_digest.clone(),
                open_points: card.open_points.clone(),
            });
            driver::person_choice_answer(&card.question_id, "yes", true)
        }
        fn run_look(&mut self, _stage: &Value) -> String {
            unreachable!()
        }
        fn run_record(&mut self, _stage: &Value) -> (String, String) {
            unreachable!()
        }
    }

    let late_privs = vec!["late-token-88".to_owned()];
    let mut port = LatePrivCheckPort { last_shown: None };
    let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
    let out = drv
        .drive_block_to_report(
            &block,
            &mut port,
            &late_privs,
            ServerCapabilitiesState::KnownWithBlocksV1,
            true,
            true,
            16,
            "t1",
        )
        .unwrap();
    match out {
        DriverOutcome::BlockReportReady { report_json, .. } => {
            assert!(
                !report_json.contains("late-token-88"),
                "late-added private value must be cleaned from wire report"
            );
        }
        other => panic!("expected BlockReportReady, got {other:?}"),
    }
    assert!(observer::audit_transcript(drv.observed_events(), &late_privs).is_empty());

    // `where`-returned block with unknown field or unsupported form_version/piece MUST be refused
    // by the same validation gate in `init_or_resume_block`.
    let mut bad_where_block = block.clone();
    bad_where_block.run_id = "run-where-bad".into();
    bad_where_block.definition["unknown_where_key"] = json!(123);
    assert!(matches!(
        drv.init_or_resume_block(&bad_where_block, "t2").unwrap(),
        Err(DriverOutcome::ValidationRejected {
            code: "unknown_field",
            ..
        })
    ));
}
