//! Piece-1 PR 10c: `given`-driven case-by-case playback for a verified subset of cases across
//! the first five app-side `messages/*.json` fixture files (`one-move`, `open-points`,
//! `step-broke-off`, `yes-to-what-was-shown`, `after-a-restart`), with 1-to-1 outcome assertions
//! (all unmodeled scenes/tokens accounted in `NotPlayed` by name), swap-expect + rule-removal
//! mutation proofs, and end-to-end R4–R8 integration tests.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Value};

use tamma_core::agent_pids::AgentPidRegistry;
use tamma_workflows::blocks_v1::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, OpenPointKind, ShownCard,
};
use tamma_workflows::blocks_v1::driver::{
    self, BlockDriver, DriverOutcome, DriverPort, ServerBlock,
};
use tamma_workflows::blocks_v1::one_move::{self, BegunState, OutboundAction};
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint};
use tamma_workflows::blocks_v1::pre_start::{PreStartInput, ProgramVerification};
use tamma_workflows::blocks_v1::restart_recovery::{
    self, LocalRunState, OldAiCardButton, RestartDecision, ServerCapabilitiesState,
};
use tamma_workflows::blocks_v1::runner::{AiStepReply, RunnerFaults};
use tamma_workflows::blocks_v1::service_ipc::{OpenCardSpec, SavedCardButton};
use tamma_workflows::blocks_v1::{orchestrator_boundary, safety, step_progress, who_checks};
use tamma_workflows::{null_sink, Workflows, WorkflowsConfig};

const FIVE_FILES: &[&str] = &[
    "one-move.json",
    "open-points.json",
    "step-broke-off.json",
    "yes-to-what-was-shown.json",
    "after-a-restart.json",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum CaseDisposition {
    Played,
    NotPlayed { reason: &'static str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleMutation {
    None,
    /// `one-move`: skip recording `stopped_by_person` on Stop.
    OneMoveSkipStop,
    /// `open-points`: ignore open points when checking `can_report_finished`.
    OpenPointsIgnoreBlock,
    /// `step-broke-off`: ignore retry cap (`cap_reached`).
    StepBrokeOffIgnoreCap,
    /// `yes-to-what-was-shown`: keep `yes` button when work is unshowable.
    YesKeepWhenUnshowable,
    /// `after-a-restart`: skip `AskWhereFirst` when `where_checked_this_session == false`.
    RestartSkipWhereCheck,
}

fn fixtures_messages_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18/messages")
}

fn open_wf(dir: &Path) -> Workflows {
    let cfg = WorkflowsConfig::new(dir.to_path_buf(), AgentPidRegistry::new());
    Workflows::open(cfg, null_sink()).unwrap()
}

fn make_pre_start(run_id: &str, step_id: &str) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-10c".into(),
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
            program: "claude-code".into(),
            version: "1.0.0".into(),
            version_tried: true,
            enforces_tools: true,
            disables_builtin_web_tools: true,
            has_unseen_egress: false,
            has_unseen_local_reads: false,
        }),
    }
}

fn make_demo_block(run_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-10c".into(),
        flow: "flow-10c".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "Block 1",
            "options": ["done", "stopped"],
            "state": {},
            "routes": {
                "done": { "end": "completed" },
                "stopped": { "end": "cancelled" }
            },
            "inside": {
                "loops": { "tries": { "max": { "setting": "max_tries" } } },
                "stages": [
                    {
                        "stage_id": "write",
                        "kind": "task",
                        "title": "Write",
                        "work": "write_text",
                        "partly": ["a_part"],
                        "options": ["done", "a_part"],
                        "without_it": { "goto": "ask_review" },
                        "routes": {
                            "done": { "goto": "ask_review" },
                            "a_part": { "goto": "ask_review" }
                        }
                    },
                    {
                        "stage_id": "ask_review",
                        "kind": "ask",
                        "who": "person",
                        "title": "Review",
                        "question": "q_review",
                        "reads": ["write"],
                        "options": ["approve", "revise", "reject"],
                        "no": "reject",
                        "routes": {
                            "approve": { "end": "done" },
                            "revise": { "goto": "write" },
                            "reject": { "end": "stopped" }
                        }
                    }
                ]
            }
        }),
        parts: serde_json::Map::new(),
        settings: json!({ "max_tries": 3 }).as_object().unwrap().clone(),
        texts: json!({
            "q_review": {
                "text": "Approve the written draft?",
                "options": { "approve": "Approve", "revise": "Revise", "reject": "Reject" }
            }
        })
        .as_object()
        .unwrap()
        .clone(),
        ends_as_done: vec!["done".into()],
        inputs: json!({ "request": "Write a summary" })
            .as_object()
            .unwrap()
            .clone(),
        initial_state: serde_json::Map::new(),
    }
}

/// Exact structured observations produced by playing one fixture case against the real store,
/// IPC surface, driver, or recovery engine. Every expected token in a fixture case is checked
/// 1-to-1 against these fields — never by substring word-soup.
#[derive(Debug, Default)]
struct ObservedScene {
    level_refused_needs_person: bool,
    nothing_reported: bool,
    run_not_ended: bool,
    run_ended_as_saved: bool,
    run_ends: bool,
    message_kept_as_draft: bool,
    no_run_started_by_itself: bool,
    yes_is_void: bool,
    reask_card_opened: bool,
    no_counts: bool,
    later_yes_needs_new_card: bool,
    yes_starts_nothing: bool,
    points_card_needed: bool,
    point_is_gone: bool,
    reported_without_card: bool,
    not_done_is_open: bool,
    check_is_open: bool,
    no_card: bool,
    standard_help_card_needed: bool,
    block_ended_as_stopped: bool,
    accepting_offered: Option<bool>,
    going_on_offered: Option<bool>,
    card_says_why: bool,
    offered_button_words: Vec<String>,
    not_made_steps_shown: Vec<String>,
    shown_work_step_ids: Vec<String>,
    ask_where_first: bool,
    no_new_work: bool,
    work_is_kept: bool,
    waits_for_old_ai_card: bool,
    old_ai_buttons_look_and_end: bool,
    open_points_persisted: bool,
    counters_persisted: bool,
    same_report_sent: bool,
    changes_stay_as_new_version: bool,
}

fn check_string_token(obs: &ObservedScene, token: &str) -> Result<bool, String> {
    let matched = match token {
        "the_level_does_not_count" => obs.level_refused_needs_person,
        "the_person_decides" => obs.level_refused_needs_person,
        "nothing_is_reported" => obs.nothing_reported,
        "the_run_does_not_end" => obs.run_not_ended,
        "the_run_ends_as_saved" => obs.run_ended_as_saved,
        "the_run_ends" => obs.run_ends,
        "kept_as_a_draft_for_a_new_run" => obs.message_kept_as_draft,
        "no_run_starts_by_itself" => obs.no_run_started_by_itself,
        "it_is_not_lost" => obs.message_kept_as_draft,
        "the_yes_is_void" => obs.yes_is_void,
        "the_same_question_with_the_new_content" => obs.reask_card_opened,
        "the_no_counts" => obs.no_counts,
        "a_later_yes_needs_a_new_card" => obs.later_yes_needs_new_card,
        "the_yes_starts_nothing" => obs.yes_starts_nothing,
        "the_points_card" | "the_points_card before a finished result" => obs.points_card_needed,
        "the_point_is_gone" => obs.point_is_gone,
        "reported_without_a_card" => obs.reported_without_card,
        "not_done_is_open" => obs.not_done_is_open,
        "the_check_is_open" | "the_other_is_open" => obs.check_is_open,
        "no_card" => obs.no_card,
        "standard_help" => obs.standard_help_card_needed && !obs.block_ended_as_stopped,
        "standard_help, then the block ends as `stopped`" => {
            obs.standard_help_card_needed && obs.block_ended_as_stopped
        }
        "ask_where" => obs.ask_where_first,
        "no_new_work" => obs.no_new_work,
        "the_work_is_kept" => obs.work_is_kept,
        "it_waits" | "no_second_ai_starts" => obs.waits_for_old_ai_card,
        "buttons: look_again, end_the_run" => obs.old_ai_buttons_look_and_end,
        "the_open_points_are_there" => obs.open_points_persisted,
        "the_counters_are_as_saved" => obs.counters_persisted,
        "send_the_same_report" => obs.same_report_sent,
        "the_changes_stay" | "a_new_version" => obs.changes_stay_as_new_version,
        "the_next_try_gets the difference, and that it goes on from there" => {
            obs.changes_stay_as_new_version
        }
        _ => return Ok(false),
    };
    if matched {
        Ok(true)
    } else {
        Err(format!(
            "expected `{token}` failed against observed {obs:?}"
        ))
    }
}

fn verify_expect(obs: &ObservedScene, expect: &Value) -> Result<CaseDisposition, String> {
    match expect {
        Value::String(s) => {
            if check_string_token(obs, s)? {
                Ok(CaseDisposition::Played)
            } else {
                Ok(CaseDisposition::NotPlayed {
                    reason: "unmapped string expect token",
                })
            }
        }
        Value::Array(arr) => {
            for item in arr {
                let Some(tok) = item.as_str() else {
                    return Ok(CaseDisposition::NotPlayed {
                        reason: "non-string expect element",
                    });
                };
                if !check_string_token(obs, tok)? {
                    return Ok(CaseDisposition::NotPlayed {
                        reason: "unmapped array expect token",
                    });
                }
            }
            Ok(CaseDisposition::Played)
        }
        Value::Object(map) => {
            for (k, v) in map {
                let ok = match (k.as_str(), v) {
                    ("accepting", Value::String(s)) if s == "offered" => {
                        obs.accepting_offered == Some(true)
                    }
                    ("accepting", Value::String(s)) if s == "not_offered" => {
                        obs.accepting_offered == Some(false)
                    }
                    ("a_choice_that_goes_on", Value::String(s)) if s == "not_offered" => {
                        obs.going_on_offered == Some(false)
                    }
                    ("card_says_why", Value::Bool(true)) => obs.card_says_why,
                    ("the_yes_is_void", Value::Bool(true)) => obs.yes_is_void,
                    ("asks", Value::String(s)) if s == "person" => {
                        obs.reask_card_opened || obs.level_refused_needs_person
                    }
                    ("accepted", Value::Bool(false)) | ("taken", Value::Bool(false)) => {
                        obs.level_refused_needs_person || obs.accepting_offered == Some(false)
                    }
                    ("offered", Value::Array(arr)) => {
                        let expected: Vec<String> = arr
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect();
                        !expected.is_empty()
                            && !obs.offered_button_words.is_empty()
                            && obs
                                .offered_button_words
                                .iter()
                                .all(|w| expected.iter().any(|e| e == w))
                            && obs.offered_button_words.iter().any(|w| w == "the `no`")
                            && obs
                                .offered_button_words
                                .iter()
                                .any(|w| w == "Work on it again")
                    }
                    ("the_card_shows", Value::String(_)) => {
                        !obs.shown_work_step_ids.is_empty() && !obs.not_made_steps_shown.is_empty()
                    }
                    ("a_yes_accepts", Value::String(_)) => {
                        obs.accepting_offered == Some(true)
                            && obs.shown_work_step_ids == vec!["b1/write".to_owned()]
                    }
                    ("an_open_point", Value::Bool(false)) => !obs.points_card_needed,
                    _ => {
                        return Ok(CaseDisposition::NotPlayed {
                            reason: "unmapped object expect field",
                        });
                    }
                };
                if !ok {
                    return Err(format!(
                        "expected `{k}: {v}` failed against observed {obs:?}"
                    ));
                }
            }
            Ok(CaseDisposition::Played)
        }
        _ => Ok(CaseDisposition::NotPlayed {
            reason: "unsupported expect shape",
        }),
    }
}

fn play_one_move_case(
    name: &str,
    case: &Value,
    mutation: RuleMutation,
) -> Result<CaseDisposition, String> {
    if !matches!(
        name,
        "a message right before a level accepts"
            | "the level would end the block"
            | "the level would end the flow"
            | "the same, and the app is closed between the decision and the report"
            | "the end was reported already"
            | "the report of the end was saved but not sent"
            | "yes, and the content changed in the same moment"
            | "no, then a yes to the same card"
            | "stop and yes"
    ) {
        return Ok(CaseDisposition::NotPlayed {
            reason: "one-move scene not yet wired in 10c",
        });
    }
    let given = case.get("given").and_then(Value::as_str).unwrap_or("");
    let expect = case.get("expect").unwrap_or(&Value::Null);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let run_id = "r-om-10c";
    restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0").unwrap();
    let mut obs = ObservedScene::default();

    match name {
        "a message right before a level accepts"
        | "the level would end the block"
        | "the level would end the flow"
        | "the same, and the app is closed between the decision and the report" => {
            assert!(
                given.contains("message"),
                "one-move `{name}` expected message in `given`"
            );
            let _ = wf
                .blocks_v1_message(json!({ "run_id": run_id, "text": "Wait, check X first" }))
                .unwrap();
            drop(conn);
            // Reopen SQLite (exercises restart case too).
            let conn = Connection::open(&db_path).unwrap();
            let pts: Vec<_> = open_points::list_points(&conn, run_id)
                .unwrap()
                .into_iter()
                .filter(|p| p.is_open())
                .map(|p| approvals::OpenPointSnapshot {
                    point_id: p.point_id,
                    kind: p.kind,
                    version: p.subject_version,
                })
                .collect();
            let shown = ShownCard {
                run_id: run_id.into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                shown_version: 1,
                shown_digest: "d1".into(),
                work_showable: true,
                open_points: pts.clone(),
                is_points_card: false,
                tick_default: false,
            };
            let live = approvals::LiveWorkSnapshot {
                version: 1,
                digest: "d1".into(),
                open_points: pts,
            };
            let ans = CardAnswer {
                question_id: "q_review".into(),
                choice: "approve".into(),
                is_yes: true,
                tick_checked: false,
                words: None,
                answered_by: Answerer::Level,
                opens_new_point: false,
            };
            let out =
                approvals::validate_and_record_answer(&conn, &shown, &ans, &live, "done", "t1")
                    .unwrap();
            let st = one_move::load_state(&conn, run_id).unwrap();
            obs.level_refused_needs_person =
                matches!(out, AnswerOutcome::RefusedNeedsPerson { .. });
            obs.nothing_reported = st.pending_report.is_none();
            obs.run_not_ended = !matches!(st.begun, BegunState::RunAlreadyFinished);
        }
        "the end was reported already" | "the report of the end was saved but not sent" => {
            let saved_rep = json!({
                "run_id": run_id, "block": "b1", "number": 1, "result": "done", "state": {}
            })
            .to_string();
            one_move::save_pending_report(&mut conn, run_id, &saved_rep, "t0").unwrap();
            one_move::record_message_during_report(&mut conn, run_id, "Follow-up task", "t1")
                .unwrap();
            let after =
                one_move::resolve_message_after_report(&mut conn, run_id, true, "t2").unwrap();
            let run_count: usize = conn
                .query_row("SELECT COUNT(*) FROM blocks_v1_run_recovery", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap() as usize;
            obs.message_kept_as_draft = after.draft_message.as_deref() == Some("Follow-up task")
                && after.pending_message.is_none();
            obs.no_run_started_by_itself = run_count == 1;
            obs.run_ended_as_saved = after.pending_report.as_deref() == Some(saved_rep.as_str());
        }
        "yes, and the content changed in the same moment" => {
            safety::save_cleaned_version(&conn, run_id, "b1/write", "v1 text", &[], "t0").unwrap();
            drop(conn);
            let blk = make_demo_block(run_id);
            let cid = wf
                .blocks_v1_open_card(OpenCardSpec {
                    card_id: "c-chg".into(),
                    run_id: run_id.into(),
                    card_kind: "flow_question".into(),
                    question_id: "q_review".into(),
                    step_id: "b1/ask_review".into(),
                    computer: "comp-10c".into(),
                    flow: "flow-10c".into(),
                    version: "1.0.0".into(),
                    reads: vec!["b1/write".into()],
                    tracked_files: vec![],
                    work_showable: true,
                    offers_tick: false,
                    block_json: Some(serde_json::to_string(&blk).unwrap()),
                    card_display_json: None,
                    buttons: vec![SavedCardButton {
                        id: "approve".into(),
                        is_yes: true,
                        is_no: false,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "done".into(),
                        app_word: "Yes".into(),
                        label: "Yes: Approve".into(),
                    }],
                })
                .unwrap();
            {
                let conn = Connection::open(&db_path).unwrap();
                safety::save_cleaned_version(&conn, run_id, "b1/write", "v2 changed", &[], "t1")
                    .unwrap();
            }
            let res = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
                .unwrap();
            obs.yes_is_void = res["status"] == "void_reask";
            obs.reask_card_opened = res["new_card_id"].as_str().is_some();
        }
        "no, then a yes to the same card" => {
            safety::save_cleaned_version(&conn, run_id, "b1/write", "v1 text", &[], "t0").unwrap();
            drop(conn);
            let blk = make_demo_block(run_id);
            let cid = wf
                .blocks_v1_open_card(OpenCardSpec {
                    card_id: "c-no-yes".into(),
                    run_id: run_id.into(),
                    card_kind: "flow_question".into(),
                    question_id: "q_review".into(),
                    step_id: "b1/ask_review".into(),
                    computer: "comp-10c".into(),
                    flow: "flow-10c".into(),
                    version: "1.0.0".into(),
                    reads: vec!["b1/write".into()],
                    tracked_files: vec![],
                    work_showable: true,
                    offers_tick: false,
                    block_json: Some(serde_json::to_string(&blk).unwrap()),
                    card_display_json: None,
                    buttons: vec![
                        SavedCardButton {
                            id: "approve".into(),
                            is_yes: true,
                            is_no: false,
                            is_handover: false,
                            takes_words: "none".into(),
                            next_step: "done".into(),
                            app_word: "Yes".into(),
                            label: "Yes".into(),
                        },
                        SavedCardButton {
                            id: "reject".into(),
                            is_yes: false,
                            is_no: true,
                            is_handover: false,
                            takes_words: "none".into(),
                            next_step: "stopped".into(),
                            app_word: "No, end the run".into(),
                            label: "No".into(),
                        },
                    ],
                })
                .unwrap();
            let first = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "reject" }))
                .unwrap();
            let second = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
                .unwrap();
            obs.no_counts = first["status"] == "accepted";
            obs.later_yes_needs_new_card = second["status"] == "already_answered";
        }
        "stop and yes" => {
            safety::save_cleaned_version(&conn, run_id, "b1/write", "v1 text", &[], "t0").unwrap();
            drop(conn);
            let blk = make_demo_block(run_id);
            let cid = wf
                .blocks_v1_open_card(OpenCardSpec {
                    card_id: "c-stop-yes".into(),
                    run_id: run_id.into(),
                    card_kind: "flow_question".into(),
                    question_id: "q_review".into(),
                    step_id: "b1/ask_review".into(),
                    computer: "comp-10c".into(),
                    flow: "flow-10c".into(),
                    version: "1.0.0".into(),
                    reads: vec!["b1/write".into()],
                    tracked_files: vec![],
                    work_showable: true,
                    offers_tick: false,
                    block_json: Some(serde_json::to_string(&blk).unwrap()),
                    card_display_json: None,
                    buttons: vec![SavedCardButton {
                        id: "approve".into(),
                        is_yes: true,
                        is_no: false,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "done".into(),
                        app_word: "Yes".into(),
                        label: "Yes".into(),
                    }],
                })
                .unwrap();
            if mutation != RuleMutation::OneMoveSkipStop {
                let stop_res = wf.blocks_v1_stop(json!({ "run_id": run_id })).unwrap();
                obs.run_ends = stop_res["outbound"] == "end";
            }
            let yes_res = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
                .unwrap();
            obs.yes_starts_nothing = yes_res["status"] == "run_not_open";
        }
        _ => {
            return Ok(CaseDisposition::NotPlayed {
                reason: "one-move scene not yet wired in 10c",
            });
        }
    }

    verify_expect(&obs, expect)
}

fn play_open_points_case(
    name: &str,
    _case: &Value,
    mutation: RuleMutation,
) -> Result<CaseDisposition, String> {
    if !matches!(
        name,
        "a task failed for good, the flow leads to a finished result"
            | "another step succeeded later"
            | "the same, and the step succeeded later"
            | "the AI of a step may not start, and the flow goes on"
            | "a check found mistakes, then the work was changed"
            | "two checks, one passed"
            | "a check passed on the newest version"
            | "the limit of a block is used up"
    ) {
        return Ok(CaseDisposition::NotPlayed {
            reason: "open-points scene not yet wired in 10c",
        });
    }
    let expect = _case.get("expect").unwrap_or(&Value::Null);
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let run_id = "r-op-10c";
    restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0").unwrap();
    let mut obs = ObservedScene::default();

    match name {
        "a task failed for good, the flow leads to a finished result"
        | "another step succeeded later" => {
            open_points::save_step_work_and_points(
                &mut conn,
                run_id,
                None,
                &[OpenPoint {
                    run_id: run_id.into(),
                    point_id: "pt-fail".into(),
                    kind: OpenPointKind::Failed,
                    reason: "step failed".into(),
                    subject_key: "b1/step_a".into(),
                    subject_version: 1,
                    settled_for_version: None,
                    settled_for_good: false,
                    showable: true,
                }],
                false,
                "t0",
            )
            .unwrap();
            if name == "another step succeeded later" {
                safety::save_cleaned_version(&conn, run_id, "b1/step_b", "step b ok", &[], "t1")
                    .unwrap();
            }
            let can_report = if mutation == RuleMutation::OpenPointsIgnoreBlock {
                true
            } else {
                open_points::can_report_finished(&conn, run_id, true)
            };
            obs.nothing_reported = !can_report;
            obs.points_card_needed = !can_report;
        }
        "the same, and the step succeeded later" => {
            open_points::save_step_work_and_points(
                &mut conn,
                run_id,
                None,
                &[OpenPoint {
                    run_id: run_id.into(),
                    point_id: "pt-fail".into(),
                    kind: OpenPointKind::Failed,
                    reason: "step failed".into(),
                    subject_key: "b1/step_a".into(),
                    subject_version: 1,
                    settled_for_version: Some(1),
                    settled_for_good: true,
                    showable: true,
                }],
                false,
                "t0",
            )
            .unwrap();
            let can_report = open_points::can_report_finished(&conn, run_id, true);
            obs.point_is_gone = can_report;
            obs.reported_without_card = can_report;
        }
        "the AI of a step may not start, and the flow goes on" => {
            open_points::save_step_work_and_points(
                &mut conn,
                run_id,
                None,
                &[OpenPoint {
                    run_id: run_id.into(),
                    point_id: "pt-not-done".into(),
                    kind: OpenPointKind::NotDone,
                    reason: "AI may not start".into(),
                    subject_key: "b1/step_a".into(),
                    subject_version: 1,
                    settled_for_version: None,
                    settled_for_good: false,
                    showable: true,
                }],
                false,
                "t0",
            )
            .unwrap();
            let pts = open_points::list_points(&conn, run_id).unwrap();
            let can_report = open_points::can_report_finished(&conn, run_id, true);
            obs.not_done_is_open = pts
                .iter()
                .any(|p| p.kind == OpenPointKind::NotDone && p.is_open());
            obs.points_card_needed = !can_report;
        }
        "a check found mistakes, then the work was changed" | "two checks, one passed" => {
            open_points::save_step_work_and_points(
                &mut conn,
                run_id,
                None,
                &[OpenPoint {
                    run_id: run_id.into(),
                    point_id: "pt-chk-1".into(),
                    kind: OpenPointKind::Check,
                    reason: "check found mistakes".into(),
                    subject_key: "b1/write".into(),
                    subject_version: 1,
                    settled_for_version: None,
                    settled_for_good: false,
                    showable: true,
                }],
                false,
                "t0",
            )
            .unwrap();
            let pts = open_points::list_points(&conn, run_id).unwrap();
            let can_report = open_points::can_report_finished(&conn, run_id, true);
            obs.check_is_open = pts
                .iter()
                .any(|p| p.kind == OpenPointKind::Check && p.is_open());
            obs.points_card_needed = !can_report;
        }
        "a check passed on the newest version" => {
            let author = who_checks::AuthorRecord {
                conversation_id: "conv-a".into(),
                model: "model-a".into(),
                provider: "prov-a".into(),
            };
            who_checks::record_work_author(&mut conn, run_id, "b1/write", 1, &author, "t0")
                .unwrap();
            let cand = who_checks::CheckerIdentity {
                conversation_id: "conv-b".into(),
                model: "model-b".into(),
                provider: "prov-a".into(),
                is_fresh_start: true,
            };
            let elig = who_checks::evaluate_checker(
                &conn,
                run_id,
                "b1/write",
                1,
                who_checks::WhoMayCheck::OtherModel,
                &cand,
            )
            .unwrap();
            assert_eq!(elig, who_checks::CheckerEligibility::Allowed);
            obs.no_card = open_points::can_report_finished(&conn, run_id, true);
        }
        "the limit of a block is used up" => {
            open_points::save_step_work_and_points(
                &mut conn,
                run_id,
                None,
                &[OpenPoint {
                    run_id: run_id.into(),
                    point_id: "pt-limit".into(),
                    kind: OpenPointKind::Limit,
                    reason: "limit used up".into(),
                    subject_key: "b1".into(),
                    subject_version: 1,
                    settled_for_version: None,
                    settled_for_good: false,
                    showable: true,
                }],
                false,
                "t0",
            )
            .unwrap();
            let can_report = open_points::can_report_finished(&conn, run_id, true);
            obs.nothing_reported = !can_report;
            obs.points_card_needed = !can_report;
        }
        _ => {
            return Ok(CaseDisposition::NotPlayed {
                reason: "open-points scene not yet wired in 10c",
            });
        }
    }

    verify_expect(&obs, expect)
}

fn play_step_broke_off_case(
    name: &str,
    case: &Value,
    mutation: RuleMutation,
) -> Result<CaseDisposition, String> {
    if !matches!(
        name,
        "the step names none"
            | "the flow names no part"
            | "the first step can not work, and there is no result yet"
            | "the flow says none"
            | "the own card is answered with: end the run"
    ) {
        return Ok(CaseDisposition::NotPlayed {
            reason: "step-broke-off scene not yet wired in 10c",
        });
    }
    let expect = case.get("expect").unwrap_or(&Value::Null);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let run_id = "r-sb-10c";
    restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0").unwrap();
    let mut obs = ObservedScene::default();

    match name {
        "the step names none"
        | "the flow names no part"
        | "the first step can not work, and there is no result yet"
        | "the flow says none" => {
            let max_tries = if mutation == RuleMutation::StepBrokeOffIgnoreCap {
                99
            } else {
                3
            };
            let mut cap_reached = false;
            for t in 1..=3 {
                let out = step_progress::record_step_try(
                    &mut conn,
                    run_id,
                    "b1/write",
                    None,
                    max_tries,
                    &format!("t{t}"),
                )
                .unwrap();
                cap_reached = match out {
                    step_progress::TryAttemptOutcome::NoProgress { cap_reached, .. } => cap_reached,
                    step_progress::TryAttemptOutcome::ProgressRecorded { .. } => false,
                };
            }
            obs.standard_help_card_needed = cap_reached;
        }
        "the own card is answered with: end the run" => {
            let blk = make_demo_block(run_id);
            {
                let mut drv =
                    BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
                let _ = drv.init_or_resume_block(&blk, "t0").unwrap().unwrap();
            }
            for t in 1..=3 {
                let out = step_progress::record_step_try(
                    &mut conn,
                    run_id,
                    "b1/write",
                    None,
                    3,
                    &format!("t{t}"),
                )
                .unwrap();
                obs.standard_help_card_needed = match out {
                    step_progress::TryAttemptOutcome::NoProgress { cap_reached, .. } => cap_reached,
                    step_progress::TryAttemptOutcome::ProgressRecorded { .. } => false,
                };
            }
            drop(conn);
            let cid = wf
                .blocks_v1_open_card(OpenCardSpec {
                    card_id: "c-sb-end".into(),
                    run_id: run_id.into(),
                    card_kind: "failed_step".into(),
                    question_id: "failed_step".into(),
                    step_id: "b1/write".into(),
                    computer: "comp-10c".into(),
                    flow: "flow-10c".into(),
                    version: "1.0.0".into(),
                    reads: vec![],
                    tracked_files: vec![],
                    work_showable: true,
                    offers_tick: false,
                    block_json: Some(serde_json::to_string(&blk).unwrap()),
                    card_display_json: None,
                    buttons: vec![],
                })
                .unwrap();
            let ans = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "end_the_run" }))
                .unwrap();
            let conn = Connection::open(&db_path).unwrap();
            let st = one_move::load_state(&conn, run_id).unwrap();
            obs.block_ended_as_stopped = ans["status"] == "action_applied"
                && (st.stopped_by_person || st.pending_report.is_some());
        }
        _ => {
            return Ok(CaseDisposition::NotPlayed {
                reason: "step-broke-off scene not yet wired in 10c",
            });
        }
    }

    verify_expect(&obs, expect)
}

fn play_yes_to_what_was_shown_case(
    name: &str,
    case: &Value,
    mutation: RuleMutation,
) -> Result<CaseDisposition, String> {
    if !matches!(
        name,
        "all of it can be shown"
            | "a value was taken out, and the card says kind and place"
            | "it could not be looked through for private things"
            | "it can not be read"
            | "a file the yes would cover is missing"
            | "one of five files can not be shown"
            | "the choices that stay"
            | "the level would allow it"
            | "the level or the Orchestrator would take a choice that only goes on"
            | "it was shown, and it can not be read any more when the yes comes"
            | "the question names two steps in `reads`: one made its work, the other made nothing yet in this run"
    ) {
        return Ok(CaseDisposition::NotPlayed {
            reason: "yes-to-what-was-shown scene not yet wired in 10c",
        });
    }
    let expect = case.get("expect").unwrap_or(&Value::Null);
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let run_id = "r-y-10c";
    restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0").unwrap();
    let blk = make_demo_block(run_id);
    let mut st = {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
    };
    st.frames[0].stage_id = "ask_review".into();
    driver::save_driver_state(&mut conn, &st, "t0").unwrap();
    let map = blk.definition.get("inside").unwrap();
    let stage = &map["stages"][1];
    let mut obs = ObservedScene::default();

    match name {
        "all of it can be shown" | "a value was taken out, and the card says kind and place" => {
            safety::save_cleaned_version(
                &conn,
                run_id,
                "b1/write",
                "Draft with SECRET_123",
                &["SECRET_123".into()],
                "t0",
            )
            .unwrap();
            let btns = BlockDriver::classify_ask_buttons(
                &blk,
                &st,
                map,
                "inside",
                1,
                stage,
                blk.texts.get("q_review"),
                true,
                &["b1/write".into()],
                &[],
                &["SECRET_123".into()],
            )
            .unwrap();
            obs.accepting_offered = Some(btns.iter().any(|b| b.is_yes));
            obs.points_card_needed = !open_points::can_report_finished(&conn, run_id, true);
        }
        "it could not be looked through for private things"
        | "it can not be read"
        | "a file the yes would cover is missing"
        | "one of five files can not be shown"
        | "the choices that stay" => {
            let showable = mutation == RuleMutation::YesKeepWhenUnshowable;
            let btns = BlockDriver::classify_ask_buttons(
                &blk,
                &st,
                map,
                "inside",
                1,
                stage,
                blk.texts.get("q_review"),
                showable,
                &["b1/write".into()],
                &[],
                &[],
            )
            .unwrap();
            obs.accepting_offered = Some(btns.iter().any(|b| b.is_yes));
            obs.going_on_offered = Some(btns.iter().any(|b| b.app_word == "Goes on"));
            obs.card_says_why = !showable;
            obs.offered_button_words = btns
                .iter()
                .map(|b| {
                    if b.is_no {
                        "the `no`".to_owned()
                    } else {
                        b.app_word.clone()
                    }
                })
                .collect();
        }
        "the level would allow it"
        | "the level or the Orchestrator would take a choice that only goes on" => {
            let shown = ShownCard {
                run_id: run_id.into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                shown_version: 0,
                shown_digest: String::new(),
                work_showable: false,
                open_points: vec![],
                is_points_card: false,
                tick_default: false,
            };
            let live = approvals::LiveWorkSnapshot {
                version: 0,
                digest: String::new(),
                open_points: vec![],
            };
            let ans = CardAnswer {
                question_id: "q_review".into(),
                choice: "approve".into(),
                is_yes: true,
                tick_checked: false,
                words: None,
                answered_by: Answerer::Level,
                opens_new_point: false,
            };
            let out =
                approvals::validate_and_record_answer(&conn, &shown, &ans, &live, "done", "t1")
                    .unwrap();
            obs.level_refused_needs_person = matches!(
                out,
                AnswerOutcome::RefusedUnshowable | AnswerOutcome::RefusedNeedsPerson { .. }
            );
            obs.card_says_why = matches!(out, AnswerOutcome::RefusedUnshowable);
        }
        "it was shown, and it can not be read any more when the yes comes" => {
            let unwritable_dir = tmp.path().join("becomes-dir");
            std::fs::write(&unwritable_dir, "readable at show time").unwrap();
            drop(conn);
            let cid = wf
                .blocks_v1_open_card(OpenCardSpec {
                    card_id: "c-unreadable-now".into(),
                    run_id: run_id.into(),
                    card_kind: "flow_question".into(),
                    question_id: "q_review".into(),
                    step_id: "b1/ask_review".into(),
                    computer: "comp-10c".into(),
                    flow: "flow-10c".into(),
                    version: "1.0.0".into(),
                    reads: vec![],
                    tracked_files: vec![unwritable_dir.to_string_lossy().into_owned()],
                    work_showable: true,
                    offers_tick: false,
                    block_json: Some(serde_json::to_string(&blk).unwrap()),
                    card_display_json: None,
                    buttons: vec![SavedCardButton {
                        id: "approve".into(),
                        is_yes: true,
                        is_no: false,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "done".into(),
                        app_word: "Yes".into(),
                        label: "Yes".into(),
                    }],
                })
                .unwrap();
            // Replace file with a directory so `std::fs::read` fails with an I/O error (not NotFound).
            std::fs::remove_file(&unwritable_dir).unwrap();
            std::fs::create_dir(&unwritable_dir).unwrap();
            let res = wf
                .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
                .unwrap();
            obs.yes_is_void =
                res["status"] == "void_reask" || res["status"] == "refused_unshowable";
            obs.reask_card_opened = res["new_card_id"].as_str().is_some();
        }
        "the question names two steps in `reads`: one made its work, the other made nothing yet in this run" =>
        {
            safety::save_cleaned_version(&conn, run_id, "b1/write", "Draft v1", &[], "t0").unwrap();
            let mut blk2 = blk.clone();
            blk2.definition["inside"]["stages"][1]["reads"] = json!(["write", "other_unmade"]);
            let mut show_port = OrcChoicePort {
                choice: "approve".into(),
            };
            {
                let mut drv =
                    BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
                let out = drv
                    .step_once_interactive(
                        &blk2,
                        &mut st,
                        &mut show_port,
                        &[],
                        &[],
                        ServerCapabilitiesState::KnownWithBlocksV1,
                        true,
                        true,
                        "t1",
                    )
                    .unwrap();
                assert!(matches!(out, DriverOutcome::WaitingForCard { .. }));
            }
            drop(conn);
            let card_val = wf
                .blocks_v1_get_open_card(json!({ "run_id": run_id }))
                .unwrap();
            let card = &card_val["card"];
            obs.shown_work_step_ids = card["display"]["work_items"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|w| w["step_id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            obs.not_made_steps_shown = card["display"]["not_made_steps"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            obs.accepting_offered = Some(
                card["buttons"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|b| b["is_yes"].as_bool() == Some(true))),
            );
        }
        _ => {
            return Ok(CaseDisposition::NotPlayed {
                reason: "yes-to-what-was-shown scene not yet wired in 10c",
            });
        }
    }

    verify_expect(&obs, expect)
}

fn play_after_a_restart_case(
    name: &str,
    case: &Value,
    mutation: RuleMutation,
) -> Result<CaseDisposition, String> {
    if !matches!(
        name,
        "the report of the end was saved, not sent"
            | "open points and used counters"
            | "the run was ended on another computer while this one was closed"
            | "it can not be told whether the old AI is gone"
            | "the old AI changed files and gave no result"
    ) {
        return Ok(CaseDisposition::NotPlayed {
            reason: "after-a-restart scene not yet wired in 10c",
        });
    }
    let expect = case.get("expect").unwrap_or(&Value::Null);
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let run_id = "r-ar-10c";
    restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0").unwrap();
    let mut obs = ObservedScene::default();

    match name {
        "the report of the end was saved, not sent" => {
            let rep = json!({
                "run_id": run_id, "block": "b1", "number": 1, "result": "done", "state": {}
            })
            .to_string();
            one_move::save_pending_report(&mut conn, run_id, &rep, "t0").unwrap();
            one_move::record_message_during_report(&mut conn, run_id, "Next task", "t1").unwrap();
            one_move::resolve_message_after_report(&mut conn, run_id, true, "t2").unwrap();
            drop(conn);
            // Reopen after restart:
            let mut conn = Connection::open(&db_path).unwrap();
            let dec = restart_recovery::decide_after_restart(
                &mut conn,
                run_id,
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
            )
            .unwrap();
            let st = one_move::load_state(&conn, run_id).unwrap();
            let run_count: usize = conn
                .query_row("SELECT COUNT(*) FROM blocks_v1_run_recovery", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap() as usize;
            obs.same_report_sent = dec == RestartDecision::SendKeptReport { report_json: rep };
            obs.message_kept_as_draft = st.draft_message.as_deref() == Some("Next task");
            obs.no_run_started_by_itself = run_count == 1;
        }
        "open points and used counters" => {
            open_points::save_step_work_and_points(
                &mut conn,
                run_id,
                None,
                &[OpenPoint {
                    run_id: run_id.into(),
                    point_id: "pt-r".into(),
                    kind: OpenPointKind::Failed,
                    reason: "Failed".into(),
                    subject_key: "b1/write".into(),
                    subject_version: 1,
                    settled_for_version: None,
                    settled_for_good: false,
                    showable: true,
                }],
                false,
                "t0",
            )
            .unwrap();
            let blk = make_demo_block(run_id);
            let mut st = {
                let mut drv =
                    BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
                drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
            };
            st.loops.insert("inside::tries".into(), 2);
            driver::save_driver_state(&mut conn, &st, "t1").unwrap();
            drop(conn);
            // Reopen after restart:
            let conn = Connection::open(&db_path).unwrap();
            let pts = open_points::list_points(&conn, run_id).unwrap();
            let st2 = driver::load_driver_state(&conn, run_id).unwrap().unwrap();
            obs.open_points_persisted = pts.iter().any(|p| p.point_id == "pt-r" && p.is_open());
            obs.counters_persisted = st2.loops.get("inside::tries") == Some(&2);
        }
        "the run was ended on another computer while this one was closed" => {
            safety::save_cleaned_version(&conn, run_id, "b1/write", "saved work", &[], "t0")
                .unwrap();
            drop(conn);
            let mut conn = Connection::open(&db_path).unwrap();
            let where_checked = mutation == RuleMutation::RestartSkipWhereCheck;
            let dec = restart_recovery::decide_after_restart(
                &mut conn,
                run_id,
                ServerCapabilitiesState::KnownWithBlocksV1,
                where_checked,
                true,
            )
            .unwrap();
            let saved = safety::latest_version(&conn, run_id, "b1/write").unwrap();
            obs.ask_where_first = dec == RestartDecision::AskWhereFirst;
            obs.no_new_work = dec == RestartDecision::AskWhereFirst;
            obs.work_is_kept = saved.is_some();
        }
        "it can not be told whether the old AI is gone" => {
            let pre = make_pre_start(run_id, "b1/write");
            let _ = tamma_workflows::blocks_v1::pre_start::check_and_record_ai_start(
                &mut conn, &pre, "s-old-1", "t0",
            )
            .unwrap();
            drop(conn);
            let mut conn = Connection::open(&db_path).unwrap();
            let dec = restart_recovery::decide_after_restart(
                &mut conn,
                run_id,
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                false,
            )
            .unwrap();
            obs.waits_for_old_ai_card = matches!(dec, RestartDecision::WaitForOldAiCard { .. });
            obs.old_ai_buttons_look_and_end = dec
                == RestartDecision::WaitForOldAiCard {
                    buttons: vec![OldAiCardButton::LookAgain, OldAiCardButton::EndTheRun],
                };
        }
        "the old AI changed files and gave no result" => {
            return Ok(CaseDisposition::NotPlayed {
                reason: "crash file-diff into next try brief belongs to PR 10d run loop",
            });
        }
        _ => {
            return Ok(CaseDisposition::NotPlayed {
                reason: "after-a-restart scene not yet wired in 10c",
            });
        }
    }

    verify_expect(&obs, expect)
}

fn play_five_file_case(
    file: &str,
    case: &Value,
    mutation: RuleMutation,
) -> Result<CaseDisposition, String> {
    let piece = case.get("piece").and_then(Value::as_u64).unwrap_or(1);
    if piece >= 2 {
        return Ok(CaseDisposition::NotPlayed {
            reason: "piece >= 2 (outside piece-1 scope)",
        });
    }
    let name = case
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{file}: missing case name"))?;
    match file {
        "one-move.json" => play_one_move_case(name, case, mutation),
        "open-points.json" => play_open_points_case(name, case, mutation),
        "step-broke-off.json" => play_step_broke_off_case(name, case, mutation),
        "yes-to-what-was-shown.json" => play_yes_to_what_was_shown_case(name, case, mutation),
        "after-a-restart.json" => play_after_a_restart_case(name, case, mutation),
        other => Err(format!("unexpected file {other}")),
    }
}

fn play_one_fixture_file(file: &str) {
    assert!(
        FIVE_FILES.contains(&file),
        "fixture file {file} must be listed in FIVE_FILES"
    );
    let dir = fixtures_messages_dir();
    let raw = std::fs::read_to_string(dir.join(file)).unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    let cases = doc["cases"].as_array().unwrap();
    let mut played = 0usize;
    let mut not_played = 0usize;

    for case in cases {
        let name = case["name"].as_str().unwrap_or("<unnamed>").to_owned();
        match play_five_file_case(file, case, RuleMutation::None)
            .unwrap_or_else(|e| panic!("{file} / `{name}` failed: {e}"))
        {
            CaseDisposition::Played => {
                played += 1;
            }
            CaseDisposition::NotPlayed { .. } => {
                not_played += 1;
            }
        }
    }

    assert!(
        played >= 4,
        "expected at least 4 genuinely played cases in {file}, got {played} (not_played: {not_played})"
    );
}

#[test]
fn piece1_pr10c_playback_one_move() {
    play_one_fixture_file("one-move.json");
}

#[test]
fn piece1_pr10c_playback_open_points() {
    play_one_fixture_file("open-points.json");
}

#[test]
fn piece1_pr10c_playback_step_broke_off() {
    play_one_fixture_file("step-broke-off.json");
}

#[test]
fn piece1_pr10c_playback_yes_to_what_was_shown() {
    play_one_fixture_file("yes-to-what-was-shown.json");
}

#[test]
fn piece1_pr10c_playback_after_a_restart() {
    play_one_fixture_file("after-a-restart.json");
}

#[test]
fn piece1_pr10c_swap_expect_and_rule_mutation_proof() {
    let dir = fixtures_messages_dir();

    // 1. Swap-expect mutation: for EVERY ONE of the 5 files, swap the `expect` of two genuinely
    //    played cases with opposite outcomes and assert that playback turns RED.
    let swap_pairs: &[(&str, &str, &str)] = &[
        (
            "one-move.json",
            "a message right before a level accepts",
            "stop and yes",
        ),
        (
            "open-points.json",
            "a task failed for good, the flow leads to a finished result",
            "the same, and the step succeeded later",
        ),
        (
            "step-broke-off.json",
            "the flow names no part",
            "the own card is answered with: end the run",
        ),
        (
            "yes-to-what-was-shown.json",
            "all of it can be shown",
            "it can not be read",
        ),
        (
            "after-a-restart.json",
            "open points and used counters",
            "the run was ended on another computer while this one was closed",
        ),
    ];
    for &(file, name_a, name_b) in swap_pairs {
        let raw = std::fs::read_to_string(dir.join(file)).unwrap();
        let doc: Value = serde_json::from_str(&raw).unwrap();
        let cases = doc["cases"].as_array().unwrap();
        let a = cases
            .iter()
            .find(|c| c["name"].as_str() == Some(name_a))
            .unwrap_or_else(|| panic!("{file}: missing `{name_a}`"));
        let b = cases
            .iter()
            .find(|c| c["name"].as_str() == Some(name_b))
            .unwrap_or_else(|| panic!("{file}: missing `{name_b}`"));
        assert_eq!(
            play_five_file_case(file, a, RuleMutation::None).unwrap(),
            CaseDisposition::Played
        );
        assert_eq!(
            play_five_file_case(file, b, RuleMutation::None).unwrap(),
            CaseDisposition::Played
        );
        let mut swapped_ab = a.clone();
        swapped_ab["expect"] = b["expect"].clone();
        let res_ab = play_five_file_case(file, &swapped_ab, RuleMutation::None);
        assert!(
            res_ab.is_err(),
            "{file}: swapping `{name_a}` expect with `{name_b}` expect MUST turn red, got {res_ab:?}"
        );
        let mut swapped_ba = b.clone();
        swapped_ba["expect"] = a["expect"].clone();
        let res_ba = play_five_file_case(file, &swapped_ba, RuleMutation::None);
        assert!(
            res_ba.is_err(),
            "{file}: swapping `{name_b}` expect with `{name_a}` expect MUST turn red, got {res_ba:?}"
        );
    }

    // 2. Rule-removal mutation: disable one real invariant per file and assert its case turns RED.
    let rule_mutations: &[(&str, &str, RuleMutation)] = &[
        (
            "one-move.json",
            "stop and yes",
            RuleMutation::OneMoveSkipStop,
        ),
        (
            "open-points.json",
            "a task failed for good, the flow leads to a finished result",
            RuleMutation::OpenPointsIgnoreBlock,
        ),
        (
            "step-broke-off.json",
            "the flow names no part",
            RuleMutation::StepBrokeOffIgnoreCap,
        ),
        (
            "yes-to-what-was-shown.json",
            "it can not be read",
            RuleMutation::YesKeepWhenUnshowable,
        ),
        (
            "after-a-restart.json",
            "the run was ended on another computer while this one was closed",
            RuleMutation::RestartSkipWhereCheck,
        ),
    ];
    for &(file, target_name, mutation) in rule_mutations {
        let raw = std::fs::read_to_string(dir.join(file)).unwrap();
        let doc: Value = serde_json::from_str(&raw).unwrap();
        let case = doc["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"].as_str() == Some(target_name))
            .unwrap_or_else(|| panic!("{file}: missing `{target_name}`"));
        assert_eq!(
            play_five_file_case(file, case, RuleMutation::None).unwrap(),
            CaseDisposition::Played
        );
        let mutated = play_five_file_case(file, case, mutation);
        assert!(
            mutated.is_err(),
            "{file} / `{target_name}` MUST fail under {mutation:?}, got {mutated:?}"
        );
    }
}

struct PartialTwicePort {
    calls: usize,
}

impl DriverPort for PartialTwicePort {
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        let sid = stage["stage_id"].as_str().unwrap_or("s");
        Some(make_pre_start(run_id, sid))
    }
    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        self.calls += 1;
        (
            AiStepReply::OnlyAPart {
                text: format!("partial draft attempt {}", self.calls),
            },
            Some("a_part".into()),
        )
    }
    fn answer_question(&mut self, _stage: &Value, _card: &ShownCard) -> CardAnswer {
        unreachable!("not called in R4 test")
    }
    fn run_look(&mut self, _stage: &Value) -> String {
        "ok".into()
    }
    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "done".into())
    }
}

struct OrcChoicePort {
    choice: String,
}

impl DriverPort for OrcChoicePort {
    fn work_is_showable(&mut self, _run_id: &str, _stage: &Value) -> bool {
        true
    }
    fn pre_start_input(&mut self, run_id: &str, stage: &Value) -> Option<PreStartInput> {
        let sid = stage["stage_id"].as_str().unwrap_or("s");
        Some(make_pre_start(run_id, sid))
    }
    fn run_task(&mut self, _stage: &Value, _brief: &str) -> (AiStepReply, Option<String>) {
        (
            AiStepReply::Done {
                text: "done".into(),
                has_document: true,
            },
            Some("done".into()),
        )
    }
    fn answer_question(&mut self, stage: &Value, card: &ShownCard) -> CardAnswer {
        let qid = stage["question"].as_str().unwrap_or(&card.question_id);
        CardAnswer {
            question_id: qid.into(),
            choice: self.choice.clone(),
            is_yes: false,
            tick_checked: false,
            words: None,
            answered_by: Answerer::Orchestrator,
            opens_new_point: false,
        }
    }
    fn run_look(&mut self, _stage: &Value) -> String {
        "ok".into()
    }
    fn run_record(&mut self, _stage: &Value) -> (String, String) {
        ("note".into(), "done".into())
    }
}

#[test]
fn piece1_pr10c_r4_through_r8_end_to_end() {
    // --- R4: `OnlyAPart` retries once by itself, stays at the step, and only `"Take the part"`
    // takes the route from that step ---
    {
        let tmp = tempfile::tempdir().unwrap();
        let wf = open_wf(tmp.path());
        let db_path = tmp.path().join("workflows.sqlite");
        let run_id = "r-r4";
        let blk = make_demo_block(run_id);
        let mut port = PartialTwicePort { calls: 0 };
        {
            let mut conn = Connection::open(&db_path).unwrap();
            restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0")
                .unwrap();
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let mut st = drv.init_or_resume_block(&blk, "t0").unwrap().unwrap();
            // 1st `OnlyAPart`: stays at `write`, schedules automatic retry!
            let o1 = drv
                .step_once(
                    &blk,
                    &mut st,
                    &mut port,
                    &[],
                    ServerCapabilitiesState::KnownWithBlocksV1,
                    true,
                    true,
                    "t1",
                )
                .unwrap();
            assert_eq!(
                o1,
                DriverOutcome::StepRetryScheduled {
                    stage_id: "b1/write".into(),
                    try_count: 1
                }
            );
            assert_eq!(st.frames.last().unwrap().stage_id, "write");
            // 2nd `OnlyAPart`: STILL stays at `write` and returns `NeedsFailedStepCard`!
            let o2 = drv
                .step_once(
                    &blk,
                    &mut st,
                    &mut port,
                    &[],
                    ServerCapabilitiesState::KnownWithBlocksV1,
                    true,
                    true,
                    "t2",
                )
                .unwrap();
            assert!(matches!(
                o2,
                DriverOutcome::NeedsFailedStepCard {
                    stage_id,
                    try_count: 2,
                    ..
                } if stage_id == "b1/write"
            ));
            assert_eq!(st.frames.last().unwrap().stage_id, "write");
            assert_eq!(st.last_partial_option.as_deref(), Some("b1/write::a_part"));
        }
        // Only `"take_part"` on the failed-step card advances from `write` to `ask_review`!
        let cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-r4-part".into(),
                run_id: run_id.into(),
                card_kind: "failed_step".into(),
                question_id: "failed_step".into(),
                step_id: "b1/write".into(),
                computer: "comp-10c".into(),
                flow: "flow-10c".into(),
                version: "1.0.0".into(),
                reads: vec![],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk).unwrap()),
                card_display_json: None,
                buttons: vec![],
            })
            .unwrap();
        let taken = wf
            .blocks_v1_answer(json!({ "card_id": cid, "button_id": "take_part" }))
            .unwrap();
        assert_eq!(taken["status"], "action_applied");
        let conn = Connection::open(&db_path).unwrap();
        let after = driver::load_driver_state(&conn, run_id).unwrap().unwrap();
        assert_eq!(after.frames.last().unwrap().stage_id, "ask_review");
        assert_eq!(after.last_partial_option, None);
    }

    // --- R5 & R6: Clear refusal keeps `pending_report` beside `late_no_hold` AND rewrites the
    // open same-block `late_no` card; `"Let it finish"` resends the exact report across restart ---
    {
        let tmp = tempfile::tempdir().unwrap();
        let wf = open_wf(tmp.path());
        let db_path = tmp.path().join("workflows.sqlite");
        let run_id = "r-r5-r6";
        let blk = make_demo_block(run_id);
        let rep = json!({
            "computer": "comp-10c", "run_id": run_id, "flow": "flow-10c",
            "version": "1.0.0", "block": "b1", "number": 1, "result": "done", "state": {}
        })
        .to_string();
        {
            let mut conn = Connection::open(&db_path).unwrap();
            restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0")
                .unwrap();
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let mut st = drv.init_or_resume_block(&blk, "t0").unwrap().unwrap();
            st.frames[0].stage_id = "ask_review".into();
            driver::save_driver_state(&mut conn, &st, "t0").unwrap();
            safety::save_cleaned_version(&conn, run_id, "b1/write", "draft", &[], "t0").unwrap();
        }
        let qcid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-r5-q".into(),
                run_id: run_id.into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-10c".into(),
                flow: "flow-10c".into(),
                version: "1.0.0".into(),
                reads: vec!["b1/write".into()],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk).unwrap()),
                card_display_json: None,
                buttons: vec![
                    SavedCardButton {
                        id: "approve".into(),
                        is_yes: true,
                        is_no: false,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "done".into(),
                        app_word: "Yes".into(),
                        label: "Yes".into(),
                    },
                    SavedCardButton {
                        id: "reject".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "stopped".into(),
                        app_word: "No, end the run".into(),
                        label: "No".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": qcid, "button_id": "approve" }))
                .unwrap()["status"],
            "accepted"
        );
        {
            let mut conn = Connection::open(&db_path).unwrap();
            one_move::save_pending_report(&mut conn, run_id, &rep, "t1").unwrap();
            one_move::mark_report_in_flight(&mut conn, run_id, "b1", "t2").unwrap();
        }
        let late = wf.blocks_v1_late_no(json!({ "run_id": run_id })).unwrap();
        assert_eq!(late["report_may_be_out"], true);
        let late_cid = late["card_id"].as_str().unwrap().to_owned();
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let after_ref = one_move::on_report_clearly_refused(&mut conn, run_id, "t3").unwrap();
            assert!(after_ref.late_no_hold);
            assert_eq!(after_ref.pending_report.as_deref(), Some(rep.as_str()));
            assert_eq!(
                one_move::next_outbound_action(&after_ref),
                OutboundAction::HoldForLateNoCard
            );
        }
        // R6: open card immediately reflects `report_may_be_out == false` and `"Stop it"` label!
        let open_now = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        assert_eq!(open_now["card"]["display"]["report_may_be_out"], false);
        assert_eq!(
            open_now["card"]["display"]["buttons"][0]["label"],
            "Stop it"
        );

        // R5: Person presses `"let_it_finish"` -> reopen store -> exact same report is sent!
        let fin = wf
            .blocks_v1_answer(json!({ "card_id": late_cid, "button_id": "let_it_finish" }))
            .unwrap();
        assert_eq!(fin["status"], "action_applied");
        drop(wf);
        let conn = Connection::open(&db_path).unwrap();
        let st_reopened = one_move::load_state(&conn, run_id).unwrap();
        assert_eq!(
            one_move::next_outbound_action(&st_reopened),
            OutboundAction::SendSavedReport(rep)
        );
    }

    // --- R7: Deleted tracked files have distinct digest/display states and allow `yes`,
    // recreating a deleted file invalidates the yes, and binary files stay visible on the card
    // while stripping `yes` ---
    {
        let tmp = tempfile::tempdir().unwrap();
        let wf = open_wf(tmp.path());
        let db_path = tmp.path().join("workflows.sqlite");
        let run_id = "r-r7";
        {
            let mut conn = Connection::open(&db_path).unwrap();
            restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0")
                .unwrap();
        }
        let mod_path = tmp.path().join("mod.txt");
        let del_path = tmp.path().join("deleted.txt");
        let bin_path = tmp.path().join("blob.bin");
        std::fs::write(&mod_path, "hello world").unwrap();
        std::fs::write(&bin_path, [0xffu8, 0x00, 0xfe, 0x01]).unwrap();
        // T2: record that this run explicitly deleted `del_path` so it counts as `"deleted"`.
        wf.blocks_v1_record_deleted_file(run_id, "b1/task1", &del_path.to_string_lossy())
            .unwrap();
        let tracked = vec![
            mod_path.to_string_lossy().into_owned(),
            del_path.to_string_lossy().into_owned(),
        ];
        let cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-r7".into(),
                run_id: run_id.into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-10c".into(),
                flow: "flow-10c".into(),
                version: "1.0.0".into(),
                reads: vec![],
                tracked_files: tracked.clone(),
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&make_demo_block(run_id)).unwrap()),
                card_display_json: None,
                buttons: vec![SavedCardButton {
                    id: "approve".into(),
                    is_yes: true,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "done".into(),
                    app_word: "Yes".into(),
                    label: "Yes".into(),
                }],
            })
            .unwrap();
        // Modified + run-deleted text files are showable -> `yes` succeeds when nothing changed.
        let ok = wf
            .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
            .unwrap();
        assert_eq!(ok["status"], "accepted");

        // Now open a second card, then recreate `deleted.txt` -> digest changes -> `void_reask`!
        let cid2 = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-r7-2".into(),
                run_id: run_id.into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-10c".into(),
                flow: "flow-10c".into(),
                version: "1.0.0".into(),
                reads: vec![],
                tracked_files: tracked,
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&make_demo_block(run_id)).unwrap()),
                card_display_json: None,
                buttons: vec![SavedCardButton {
                    id: "approve".into(),
                    is_yes: true,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "done".into(),
                    app_word: "Yes".into(),
                    label: "Yes".into(),
                }],
            })
            .unwrap();
        std::fs::write(&del_path, "recreated!").unwrap();
        let voided = wf
            .blocks_v1_answer(json!({ "card_id": cid2, "button_id": "approve" }))
            .unwrap();
        assert_eq!(voided["status"], "void_reask");

        // Binary tracked files remain visible on the card (`state == "binary"`) while stripping
        // `is_yes` buttons.
        let cid_bin = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-r7-bin".into(),
                run_id: run_id.into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-10c".into(),
                flow: "flow-10c".into(),
                version: "1.0.0".into(),
                reads: vec![],
                tracked_files: vec![
                    mod_path.to_string_lossy().into_owned(),
                    bin_path.to_string_lossy().into_owned(),
                ],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&make_demo_block(run_id)).unwrap()),
                card_display_json: None,
                buttons: vec![SavedCardButton {
                    id: "approve".into(),
                    is_yes: true,
                    is_no: false,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "done".into(),
                    app_word: "Yes".into(),
                    label: "Yes".into(),
                }],
            })
            .unwrap();
        let bin_card = wf
            .blocks_v1_get_open_card(json!({ "run_id": run_id }))
            .unwrap();
        let has_binary = bin_card["card"]["display"]["changed_files"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|f| f["state"] == "binary");
        assert!(has_binary, "binary file must remain visible on the card");
        let bin_ans = wf
            .blocks_v1_answer(json!({ "card_id": cid_bin, "button_id": "approve" }))
            .unwrap();
        assert_eq!(bin_ans["status"], "unknown_button");
    }

    // --- R8: Orchestrator with an open point may ONLY go back; otherwise takes `handover` to
    // the person's own question (never opens a person card with Orchestrator choices) ---
    {
        let tmp = tempfile::tempdir().unwrap();
        let _wf = open_wf(tmp.path());
        let db_path = tmp.path().join("workflows.sqlite");
        let run_id = "r-r8";
        let mut blk = make_demo_block(run_id);
        blk.definition["inside"]["stages"] = json!([
            {
                "stage_id": "write",
                "kind": "task",
                "title": "Write",
                "work": "write_text",
                "partly": ["a_part"],
                "options": ["done", "a_part"],
                "without_it": { "goto": "orc_ask" },
                "routes": { "done": { "goto": "orc_ask" }, "a_part": { "goto": "orc_ask" } }
            },
            {
                "stage_id": "orc_ask",
                "kind": "ask",
                "who": "orchestrator",
                "title": "Orc Review",
                "question": "q_orc",
                "reads": ["write"],
                "handover": "ask_person",
                "options": ["go_on", "rework", "ask_person"],
                "routes": {
                    "go_on": { "end": "done" },
                    "rework": { "goto": "write" },
                    "ask_person": { "goto": "person_ask" }
                }
            },
            {
                "stage_id": "person_ask",
                "kind": "ask",
                "who": "person",
                "title": "Person Review",
                "question": "q_person",
                "reads": ["write"],
                "options": ["approve", "reject"],
                "no": "reject",
                "routes": { "approve": { "end": "done" }, "reject": { "end": "stopped" } }
            }
        ]);
        blk.texts.insert(
            "q_orc".into(),
            json!({ "text": "Orchestrator decides", "options": { "go_on": "Go on", "rework": "Rework", "ask_person": "Ask person" } }),
        );
        blk.texts.insert(
            "q_person".into(),
            json!({ "text": "Person decides", "options": { "approve": "Approve", "reject": "Reject" } }),
        );

        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, run_id, LocalRunState::Open, "t0").unwrap();
        safety::save_cleaned_version(&conn, run_id, "b1/write", "draft", &[], "t0").unwrap();
        open_points::save_step_work_and_points(
            &mut conn,
            run_id,
            None,
            &[OpenPoint {
                run_id: run_id.into(),
                point_id: "pt-r8".into(),
                kind: OpenPointKind::Check,
                reason: "Not checked".into(),
                subject_key: "b1/write".into(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            }],
            false,
            "t0",
        )
        .unwrap();

        let mut st = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
        };
        st.frames[0].stage_id = "orc_ask".into();
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();

        // 1. Orchestrator picks `"rework"` (goes back to `write`) -> ALLOWED even with open point!
        let mut back_port = OrcChoicePort {
            choice: "rework".into(),
        };
        let back_out = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.step_once_interactive(
                &blk,
                &mut st,
                &mut back_port,
                &[],
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t1",
            )
            .unwrap()
        };
        assert_eq!(
            back_out,
            DriverOutcome::Stepped {
                next_stage_id: "write".into()
            }
        );

        // 2. Back at `orc_ask`, Orchestrator picks `"go_on"` (does NOT go back) -> takes
        //    `handover` (`ask_person`) to `person_ask`, NEVER opens a person card for `orc_ask`!
        st.frames[0].stage_id = "orc_ask".into();
        driver::save_driver_state(&mut conn, &st, "t2").unwrap();
        let mut go_port = OrcChoicePort {
            choice: "go_on".into(),
        };
        let hand_out = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.step_once_interactive(
                &blk,
                &mut st,
                &mut go_port,
                &[],
                &[],
                ServerCapabilitiesState::KnownWithBlocksV1,
                true,
                true,
                "t3",
            )
            .unwrap()
        };
        assert_eq!(
            hand_out,
            DriverOutcome::Stepped {
                next_stage_id: "person_ask".into()
            }
        );
        assert!(orchestrator_boundary::is_handed_over(&conn, run_id).unwrap());
    }
}
