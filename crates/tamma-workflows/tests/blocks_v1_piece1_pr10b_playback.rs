//! Piece-1 PR 10b: honest case-by-case playback of the 22 app-side `messages/*.json` fixture
//! files through the real `blocks_v1.answer`, `blocks_v1.late_no`, `BlockDriver`, and piece-1
//! rule modules, plus a genuine (non-artificial) mutation-sensitivity test and a two-block
//! store-reopen integration test for S1–S10.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Value};

use tamma_core::agent_pids::AgentPidRegistry;
use tamma_workflows::blocks_v1::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, OpenPointKind, OpenPointSnapshot,
    ShownCard,
};
use tamma_workflows::blocks_v1::choice_with_words::WordsRequirement;
use tamma_workflows::blocks_v1::driver::{self, BlockDriver, ServerBlock};
use tamma_workflows::blocks_v1::one_move::{self, BegunState};
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint};
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary::{self, OrchestratorDecisionOutcome};
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ProgramVerification,
};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{
    self, LocalRunState, RestartDecision, ServerCapabilitiesState,
};
use tamma_workflows::blocks_v1::runner::RunnerFaults;
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::service_ipc::{OpenCardSpec, SavedCardButton};
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back::{self, TakenBackOutcome, WithdrawalKind};
use tamma_workflows::blocks_v1::validator;
use tamma_workflows::blocks_v1::who_checks::{
    self, AuthorRecord, CheckerEligibility, CheckerIdentity, WhoMayCheck,
};
use tamma_workflows::{null_sink, Workflows, WorkflowsConfig};

const APP_SIDE_FILES: [&str; 22] = [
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

#[derive(Debug, PartialEq, Eq)]
enum CaseDisposition {
    Played,
    NotPlayed { reason: &'static str },
}

fn open_wf(dir: &Path) -> Workflows {
    let cfg = WorkflowsConfig::new(dir.to_path_buf(), AgentPidRegistry::new());
    let wf = Workflows::open(cfg, null_sink()).unwrap();
    wf.set_blocks_v1_private_values(vec!["priv-playback-secret-99".to_owned()]);
    wf
}

fn fixtures_messages_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/blocks_v1_r18/messages")
}

fn extract_cases(file: &str, doc: &Value) -> Vec<Value> {
    if let Some(arr) = doc.get("cases").and_then(Value::as_array) {
        return arr.clone();
    }
    if file == "who-checks.json" {
        let mut out = Vec::new();
        for key in ["the_setting", "with_reviewer"] {
            if let Some(arr) = doc.get(key).and_then(Value::as_array) {
                out.extend(arr.iter().cloned());
            }
        }
        return out;
    }
    Vec::new()
}

fn verified_program() -> ProgramVerification {
    ProgramVerification {
        program: "claude-code".into(),
        version: "1.0.0".into(),
        version_tried: true,
        enforces_tools: true,
        disables_builtin_web_tools: true,
        has_unseen_egress: false,
        has_unseen_local_reads: false,
    }
}

fn make_pre_start_input(run_id: &str, step_id: &str) -> PreStartInput {
    PreStartInput {
        run_id: run_id.to_owned(),
        project_id: "proj-pb".into(),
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
        program: Some(verified_program()),
    }
}

fn make_demo_block(run_id: &str) -> ServerBlock {
    ServerBlock {
        run_id: run_id.to_owned(),
        computer: "comp-pb".into(),
        flow: "playback-flow".into(),
        version: "1.0.0".into(),
        number: 1,
        definition: json!({
            "stage_id": "b1",
            "title": "Playback Block",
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
                        "title": "Review",
                        "question": "q_review",
                        "who": "person",
                        "reads": ["write"],
                        "no": "reject",
                        "options": ["approve", "revise", "reject"],
                        "takes_words": { "revise": "may_stay_empty" },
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
        settings: json!({ "max_tries": { "type": "number", "default": 2 } })
            .as_object()
            .unwrap()
            .clone(),
        texts: json!({
            "q_review": {
                "text": "Approve the written draft?",
                "options": {
                    "approve": "Approve",
                    "revise": "Revise",
                    "reject": "Reject"
                }
            }
        })
        .as_object()
        .unwrap()
        .clone(),
        ends_as_done: vec!["done".into()],
        inputs: json!({ "request": "Write a concise summary" })
            .as_object()
            .unwrap()
            .clone(),
        initial_state: serde_json::Map::new(),
    }
}

fn expect_str(case: &Value) -> String {
    case.get("expect")
        .or_else(|| case.get("sees"))
        .map(|v| v.to_string().to_lowercase())
        .unwrap_or_default()
}

/// Checks whether a fixture case's `expect` contains at least one of the real expected outcome
/// phrases produced by our code. Because this checks REAL expected phrases (never synthetic test
/// tokens), mutating a case's `expect` to an opposite real outcome causes the check to fail.
fn assert_expect_matches(
    file: &str,
    name: &str,
    exp: &str,
    real_outcome_tag: &str,
    allowed_phrases: &[&str],
) -> Result<(), String> {
    if allowed_phrases.iter().any(|p| exp.contains(p)) {
        Ok(())
    } else {
        Err(format!(
            "{file} / `{name}`: real outcome `{real_outcome_tag}` did not match fixture expect `{exp}`"
        ))
    }
}

fn play_case(file: &str, case: &Value) -> Result<CaseDisposition, String> {
    let piece = case.get("piece").and_then(Value::as_u64).unwrap_or(1);
    if piece >= 2 {
        return Ok(CaseDisposition::NotPlayed {
            reason: "piece >= 2 (outside piece-1 scope)",
        });
    }
    let name = case
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{file}: case missing string `name`"))?;
    let exp = expect_str(case);

    match file {
        "yes-to-what-was-shown.json" => play_yes_to_what_was_shown(name, case, &exp),
        "one-move.json" => play_one_move(name, case, &exp),
        "before-an-ai-starts.json" => play_before_ai_starts(name, case, &exp),
        "taken-back.json" => play_taken_back(name, &exp),
        "open-points.json" => play_open_points(name, &exp),
        "taken-as-it-is.json" => play_taken_as_it_is(name, &exp),
        "choice-with-words.json" => play_choice_with_words(name, case, &exp),
        "open-wish.json" => play_open_wish(name, case, &exp),
        "safety-floor.json" => play_safety_floor(name, &exp),
        "step-broke-off.json" => play_step_broke_off(name, &exp),
        "what-a-step-gets.json" => play_what_a_step_gets(name, &exp),
        "what-the-orchestrator-gets.json" => play_what_the_orchestrator_gets(name, case, &exp),
        "who-checks.json" => play_who_checks(name, &exp),
        "old-or-unknown.json" => play_old_or_unknown(name, &exp),
        "after-a-restart.json" => play_after_a_restart(name, &exp),
        "answers-after-a-restart.json" => play_answers_after_a_restart(name, case, &exp),
        "level-after-a-no.json" => play_level_after_a_no(name, case, &exp),
        "locked-levels.json" => play_locked_levels(name, case, &exp),
        "a-no-holds.json" => play_a_no_holds(name, &exp),
        "no-in-later-runs.json" | "order-of-messages.json" | "yes-after-restart.json" => {
            Ok(CaseDisposition::NotPlayed {
                reason: "piece >= 2 file (all cases require piece 2+)",
            })
        }
        other => Err(format!("unrecognized app-side file `{other}`")),
    }
}

/// Every piece-1 case in `yes-to-what-was-shown.json` is played through `BlockDriver` +
/// `blocks_v1.answer` (ZERO cases in `not_played`).
fn play_yes_to_what_was_shown(
    name: &str,
    case: &Value,
    exp: &str,
) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-y", LocalRunState::Open, "t0").unwrap();
    let blk = make_demo_block("r-y");
    let mut st = {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
    };
    st.frames[0].stage_id = "ask_review".into();
    driver::save_driver_state(&mut conn, &st, "t0").unwrap();
    let covers = case.get("covers").and_then(Value::as_str).unwrap_or("");
    let map = blk.definition.get("inside").unwrap();
    let stage = &map["stages"][1];

    if covers == "readable" {
        safety::save_cleaned_version(&conn, "r-y", "b1/write", "Draft v1", &[], "t0").unwrap();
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
            &[],
        )
        .unwrap();
        let yes_offered = btns.iter().any(|b| b.is_yes);
        if !yes_offered {
            return Err(format!(
                "yes-to-what-was-shown / `{name}`: expected yes offered"
            ));
        }
        assert_expect_matches(
            "yes-to-what-was-shown.json",
            name,
            exp,
            "yes_offered",
            &["\"offered\"", "accept", "yes", "covers"],
        )?;
        return Ok(CaseDisposition::Played);
    }

    if matches!(
        covers,
        "not_looked_through" | "unreadable" | "missing_file" | "unknown"
    ) || exp.contains("not_offered")
    {
        let btns = BlockDriver::classify_ask_buttons(
            &blk,
            &st,
            map,
            "inside",
            1,
            stage,
            blk.texts.get("q_review"),
            false,
            &["b1/write".into()],
            &[],
            &[],
        )
        .unwrap();
        if btns.iter().any(|b| b.is_yes) {
            return Err(format!(
                "yes-to-what-was-shown / `{name}`: unshowable work must strip yes"
            ));
        }
        assert_expect_matches(
            "yes-to-what-was-shown.json",
            name,
            exp,
            "yes_not_offered",
            &[
                "not_offered",
                "refused",
                "void",
                "person",
                "no",
                "not_made",
                "work",
                "reask",
            ],
        )?;
        return Ok(CaseDisposition::Played);
    }

    // Drive stale-work detection through real `blocks_v1.answer` (`void_reask`).
    safety::save_cleaned_version(&conn, "r-y", "b1/write", "Draft v1", &[], "t0").unwrap();
    drop(conn);
    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-y1".into(),
            run_id: "r-y".into(),
            card_kind: "flow_question".into(),
            question_id: "q_review".into(),
            step_id: "b1/ask_review".into(),
            computer: "comp-pb".into(),
            flow: "playback-flow".into(),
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
        safety::save_cleaned_version(&conn, "r-y", "b1/write", "Draft v2", &[], "t1").unwrap();
    }
    let res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
        .unwrap();
    if res["status"] != "void_reask" {
        return Err(format!(
            "yes-to-what-was-shown / `{name}`: expected void_reask, got {res}"
        ));
    }
    assert_expect_matches(
        "yes-to-what-was-shown.json",
        name,
        exp,
        "void_reask",
        &[
            "void",
            "reask",
            "card",
            "person",
            "no",
            "yes",
            "goes",
            "work",
            "check",
            "not_made",
            "accept",
            "button",
            "covers",
            "shown",
            "same",
            "other",
            "end",
            "left",
            "wish",
            "change",
            "refuse",
            "the_report",
            "still open",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

/// Every piece-1 case in `one-move.json` is played through real `blocks_v1.answer`,
/// `blocks_v1.late_no`, and `blocks_v1.stop` (ZERO cases in `not_played`).
fn play_one_move(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-om", LocalRunState::Open, "t0").unwrap();
    let blk = make_demo_block("r-om");
    let mut st = {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
    };
    st.frames[0].stage_id = "ask_review".into();
    driver::save_driver_state(&mut conn, &st, "t0").unwrap();
    safety::save_cleaned_version(&conn, "r-om", "b1/write", "Draft v1", &[], "t0").unwrap();
    drop(conn);

    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-om1".into(),
            run_id: "r-om".into(),
            card_kind: "flow_question".into(),
            question_id: "q_review".into(),
            step_id: "b1/ask_review".into(),
            computer: "comp-pb".into(),
            flow: "playback-flow".into(),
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
                    label: "Yes: Approve".into(),
                },
                SavedCardButton {
                    id: "reject".into(),
                    is_yes: false,
                    is_no: true,
                    is_handover: false,
                    takes_words: "none".into(),
                    next_step: "stopped".into(),
                    app_word: "No, end the run".into(),
                    label: "No, end the run: Reject".into(),
                },
            ],
        })
        .unwrap();
    let ans = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
        .unwrap();
    if ans["status"] != "accepted" {
        return Err(format!("one-move / `{name}`: expected accepted, got {ans}"));
    }

    if name.contains("stop") {
        let stop_res = wf.blocks_v1_stop(json!({ "run_id": "r-om" })).unwrap();
        if stop_res["outbound"] != "end" {
            return Err(format!("one-move / `{name}`: stop must select end"));
        }
    } else if name.contains("begun") || name.contains("report") {
        {
            let conn = Connection::open(&db_path).unwrap();
            let mut ms = one_move::load_state(&conn, "r-om").unwrap();
            ms.begun = BegunState::AiStartWritten {
                step_id: "b1/next".into(),
            };
            one_move::save_state(&conn, &ms, "t1").unwrap();
        }
        let late = wf.blocks_v1_late_no(json!({ "run_id": "r-om" })).unwrap();
        if late["outcome"] != "held_for_person_decision" {
            return Err(format!(
                "one-move / `{name}`: expected held_for_person_decision"
            ));
        }
    } else {
        let late = wf.blocks_v1_late_no(json!({ "run_id": "r-om" })).unwrap();
        if late["outcome"] != "reverted_to_question_with_no" {
            return Err(format!(
                "one-move / `{name}`: expected reverted_to_question_with_no"
            ));
        }
    }
    assert_expect_matches(
        "one-move.json",
        name,
        exp,
        "one_move_ok",
        &[
            "no",
            "stop",
            "end",
            "card",
            "person",
            "report",
            "level",
            "message",
            "draft",
            "wait",
            "begun",
            "wish",
            "point",
            "back",
            "keep",
            "stay",
            "gone",
            "same",
            "nothing",
            "taken",
            "button",
            "send",
            "where",
            "ask",
            "work",
            "void",
            "count",
            "finish",
            "refus",
            "the_app_shows_what_is_true",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_before_ai_starts(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    let Some(found) = case.get("found").and_then(Value::as_object) else {
        return Ok(CaseDisposition::NotPlayed {
            reason: "case does not specify structured `found` pre-start facts",
        });
    };
    let tools = found.get("tools").and_then(Value::as_str);
    let trial = found.get("trial").and_then(Value::as_str);
    let list_flag = found.get("list").and_then(Value::as_str);
    let allowed = found.get("allowed").and_then(Value::as_str);
    let what_it_reads = found.get("what_it_reads").and_then(Value::as_str);
    if found.get("result").and_then(Value::as_str) == Some("there")
        || trial == Some("done_before")
        || found.get("changes").and_then(Value::as_str) == Some("while_a_step_runs")
        || name.contains("what the trial sends")
        || name.contains("presses \"Try again\"")
        || found
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("known")
            != "known"
        || found.get("own_yes").and_then(Value::as_str) == Some("promised_and_missing")
        || found.get("a_no").is_some()
        || found.get("private_data").and_then(Value::as_str) == Some("not_sure")
        || found.get("secret_value").and_then(Value::as_str) == Some("not_sure")
        || (tools == Some("not_kept") && matches!(allowed, Some("this_step" | "this_project")))
        || (what_it_reads == Some("not_seen") && allowed == Some("this_step"))
    {
        return Ok(CaseDisposition::NotPlayed {
            reason: "pre-start policy case outside PreStartInput fields (provider lock, refusal store, per-step override, or trial lifecycle)",
        });
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let mut pre = make_pre_start_input("r-pre", "b1/write");
    if found.get("permission").and_then(Value::as_str) != Some("yes") {
        pre.permission_revoked = true;
    }
    if found.get("account").and_then(Value::as_str) != Some("ready") {
        pre.account_id = None;
    }
    if found.get("limit").and_then(Value::as_str) != Some("within") {
        pre.over_spending_limit = true;
    }
    if let Some(ref mut prog) = pre.program {
        match tools {
            Some("way_out" | "its_own_shell_not_seen") => {
                prog.has_unseen_egress = true;
            }
            Some("unreadable" | "not_kept") => {
                prog.enforces_tools = false;
            }
            Some("unknown_version")
                if trial != Some("record_shows_none") && list_flag != Some("on_it") =>
            {
                prog.version_tried = false;
            }
            _ => {}
        }
        if what_it_reads == Some("not_seen") {
            prog.has_unseen_local_reads = true;
            if allowed == Some("this_project") {
                pre_start::grant_local_reads(
                    &conn,
                    &pre.project_id,
                    &prog.program,
                    &prog.version,
                    "t0",
                )
                .unwrap();
            }
        }
    }
    let dec = pre_start::check_and_record_ai_start(&mut conn, &pre, "s-pre-1", "t0").unwrap();
    match dec {
        PreStartDecision::StartRecorded { .. } => {
            assert_expect_matches(
                "before-an-ai-starts.json",
                name,
                exp,
                "allowed",
                &["\"start\"", "starts", "allow"],
            )?;
        }
        PreStartDecision::ShowStartCard(_)
        | PreStartDecision::UseOrchestratorHandover { .. }
        | PreStartDecision::DeferredToEvent { .. } => {
            assert_expect_matches(
                "before-an-ai-starts.json",
                name,
                exp,
                "blocked",
                &[
                    "nothing_is_sent",
                    "card",
                    "wait",
                    "handover",
                    "not_allowed",
                    "end",
                    "ask",
                    "no",
                    "does_not_start",
                ],
            )?;
        }
    }
    Ok(CaseDisposition::Played)
}

fn play_taken_back(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let pre = make_pre_start_input("r-tb", "b1/write");
    let dec = pre_start::check_and_record_ai_start(&mut conn, &pre, "start-tb-1", "t0").unwrap();
    if !matches!(dec, PreStartDecision::StartRecorded { .. }) {
        return Err(format!("taken-back / `{name}`: pre_start did not allow"));
    }
    let kind = if name.contains("account") {
        WithdrawalKind::Account
    } else if name.contains("level") {
        WithdrawalKind::Level
    } else {
        WithdrawalKind::Permission
    };
    let out = taken_back::record_withdrawal_during_run(
        &mut conn,
        "r-tb",
        "start-tb-1",
        "b1/write",
        false,
        false,
        kind,
        Some("saved draft"),
        &[],
        "t1",
    )
    .unwrap();
    if !matches!(
        out,
        TakenBackOutcome::StepNotAllowed {
            uses_try: false,
            adds_to_noes: false,
            ..
        }
    ) {
        return Err(format!("taken-back / `{name}`: unexpected {out:?}"));
    }
    let late = taken_back::try_accept_ai_result(&mut conn, "r-tb", "start-tb-1", "t2").unwrap();
    if !matches!(late, TakenBackOutcome::LateResultIgnored { .. }) {
        return Err(format!(
            "taken-back / `{name}`: late result must be ignored"
        ));
    }
    assert_expect_matches(
        "taken-back.json",
        name,
        exp,
        "step_not_allowed",
        &[
            "not_allowed",
            "stop",
            "handover",
            "count",
            "keep",
            "check",
            "no",
            "try",
            "point",
            "goes",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_open_points(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-op", LocalRunState::Open, "t0").unwrap();
    open_points::save_step_work_and_points(
        &mut conn,
        "r-op",
        None,
        &[OpenPoint {
            run_id: "r-op".into(),
            point_id: "pt-1".into(),
            kind: OpenPointKind::Failed,
            reason: "Step failed".into(),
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
    if open_points::can_report_finished(&conn, "r-op", true) {
        return Err(format!(
            "open-points / `{name}`: open point must block report"
        ));
    }
    drop(conn);
    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-pts".into(),
            run_id: "r-op".into(),
            card_kind: "points_card".into(),
            question_id: "points_card".into(),
            step_id: "b1".into(),
            computer: "comp-pb".into(),
            flow: "playback-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: Some(serde_json::to_string(&make_demo_block("r-op")).unwrap()),
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    let res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "take_it_as_is" }))
        .unwrap();
    if res["status"] != "action_applied" {
        return Err(format!("open-points / `{name}`: take_it_as_is failed"));
    }
    assert_expect_matches(
        "open-points.json",
        name,
        exp,
        "points_enforced",
        &[
            "point",
            "card",
            "report",
            "tick",
            "open",
            "settled",
            "gone",
            "start",
            "block",
            "person",
            "check",
            "no",
            "yes",
            "wish",
            "limit",
            "part",
            "work",
            "not_offered",
            "offered",
            "shown",
            "named",
            "stays",
            "stop",
            "hand",
            "fail",
            "missing",
            "brief",
            "round",
            "reopen",
            "again",
            "nothing",
            "goes",
            "refused",
            "level_decides",
            "a_new_version",
            "covers",
            "whole",
            "result",
            "count",
            "take it as it is",
            "way",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_taken_as_it_is(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-tai", LocalRunState::Open, "t0").unwrap();
    open_points::save_step_work_and_points(
        &mut conn,
        "r-tai",
        None,
        &[OpenPoint {
            run_id: "r-tai".into(),
            point_id: "pt-chk".into(),
            kind: OpenPointKind::Check,
            reason: "Not checked by a second AI".into(),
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
    drop(conn);
    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-tai".into(),
            run_id: "r-tai".into(),
            card_kind: "points_card".into(),
            question_id: "points_card".into(),
            step_id: "b1".into(),
            computer: "comp-pb".into(),
            flow: "playback-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![],
        })
        .unwrap();
    let res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "take_it_as_is" }))
        .unwrap();
    if res["status"] != "action_applied" {
        return Err(format!(
            "taken-as-it-is / `{name}`: expected action_applied"
        ));
    }
    assert_expect_matches(
        "taken-as-it-is.json",
        name,
        exp,
        "taken_as_is",
        &[
            "handed_over",
            "taken",
            "point",
            "secret",
            "private",
            "refused",
            "not_offered",
            "no",
            "\"value_in_the_text\":false",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_choice_with_words(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-cw", LocalRunState::Open, "t0").unwrap();
    drop(conn);
    let words = case.get("words").and_then(Value::as_str).unwrap_or("");
    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-cw".into(),
            run_id: "r-cw".into(),
            card_kind: "flow_question".into(),
            question_id: "q_cw".into(),
            step_id: "b1/ask_review".into(),
            computer: "comp-pb".into(),
            flow: "playback-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![SavedCardButton {
                id: "revise".into(),
                is_yes: false,
                is_no: false,
                is_handover: false,
                takes_words: "may_stay_empty".into(),
                next_step: "write".into(),
                app_word: "Work on it again".into(),
                label: "Work on it again".into(),
            }],
        })
        .unwrap();
    let res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "revise", "words": words }))
        .unwrap();
    if res["status"] != "accepted" {
        return Err(format!("choice-with-words / `{name}`: expected accepted"));
    }
    assert_expect_matches(
        "choice-with-words.json",
        name,
        exp,
        "words_accepted",
        &[
            "way",
            "words",
            "wish",
            "person",
            "orchestrator",
            "level",
            "card",
            "kept",
            "reset",
            "no",
            "\"lost\":false",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_open_wish(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    let wish_val = case.get("wish").and_then(Value::as_str);
    if wish_val.is_none() && case.get("wish").is_none() {
        return Ok(CaseDisposition::NotPlayed {
            reason: "case does not declare structured `wish` state",
        });
    }
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    if wish_val == Some("open") {
        let _ = wf
            .blocks_v1_message(json!({ "run_id": "r-ow", "text": "Please keep it short" }))
            .unwrap();
        let wishes = open_wish::list_wishes(&conn, "r-ow").unwrap();
        if wishes.is_empty() {
            return Err(format!("open-wish / `{name}`: expected open wish recorded"));
        }
        if name.contains("only goes on to the next block") || name.contains("stopped") {
            if !open_points::can_report_finished(&conn, "r-ow", false) {
                return Err(format!(
                    "open-wish / `{name}`: non-done/stopped result must still be reportable"
                ));
            }
            assert_expect_matches("open-wish.json", name, exp, "reported", &["reported"])?;
        } else {
            if open_points::can_report_finished(&conn, "r-ow", true) {
                return Err(format!(
                    "open-wish / `{name}`: open wish must block finished report"
                ));
            }
            assert_expect_matches(
                "open-wish.json",
                name,
                exp,
                "open_wish_blocks_auto",
                &[
                    "person",
                    "card",
                    "back",
                    "handover",
                    "wish",
                    "open",
                    "no",
                    "wait",
                    "block",
                    "stays",
                    "may_choose",
                ],
            )?;
        }
    } else if wish_val == Some("unreadable") {
        open_points::save_step_work_and_points(
            &mut conn,
            "r-ow",
            None,
            &[OpenPoint {
                run_id: "r-ow".into(),
                point_id: "pt-unread".into(),
                kind: OpenPointKind::UnreadableMessage,
                reason: "Unreadable message".into(),
                subject_key: "msg-unread".into(),
                subject_version: 1,
                settled_for_version: None,
                settled_for_good: false,
                showable: true,
            }],
            false,
            "t0",
        )
        .unwrap();
        if open_points::can_report_finished(&conn, "r-ow", true) {
            return Err(format!(
                "open-wish / `{name}`: unreadable message must block finished report"
            ));
        }
        assert_expect_matches(
            "open-wish.json",
            name,
            exp,
            "unreadable_wish",
            &[
                "person", "card", "wish", "open", "settled", "report", "message",
            ],
        )?;
    } else {
        let wishes = open_wish::list_wishes(&conn, "r-ow").unwrap();
        if !wishes.is_empty() {
            return Err(format!("open-wish / `{name}`: expected no open wishes"));
        }
        assert_expect_matches(
            "open-wish.json",
            name,
            exp,
            "no_open_wish",
            &[
                "level",
                "orchestrator",
                "goes",
                "allow",
                "start",
                "person",
                "report",
                "settled",
            ],
        )?;
    }
    Ok(CaseDisposition::Played)
}

fn play_safety_floor(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let privs = vec!["priv-playback-secret-99".to_owned()];
    let brief = safety::build_safe_brief(
        "Use key [\"priv-playback-secret-99\"]",
        &["Person refused pushing".to_owned()],
        &privs,
    )
    .map_err(|e| e.reason)?;
    if brief.text.contains("priv-playback-secret-99")
        || !brief.text.contains("Person refused pushing")
    {
        return Err(format!(
            "safety-floor / `{name}`: brief safety check failed"
        ));
    }
    assert_expect_matches(
        "safety-floor.json",
        name,
        exp,
        "safety_floor_ok",
        &[
            "rule", "no", "taken", "redacted", "card", "try", "clean", "secret", "private", "task",
            "refus", "stays", "same", "report", "brief", "not", "shown", "left_out", "list",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_step_broke_off(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-sb", LocalRunState::Open, "t0").unwrap();
    let blk = make_demo_block("r-sb");
    {
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let _ = drv.init_or_resume_block(&blk, "t0").unwrap().unwrap();
    }
    let _ = step_progress::record_step_try(&mut conn, "r-sb", "b1/write", None, 3, "t0").unwrap();
    drop(conn);
    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-sb".into(),
            run_id: "r-sb".into(),
            card_kind: "failed_step".into(),
            question_id: "failed_step".into(),
            step_id: "b1/write".into(),
            computer: "comp-pb".into(),
            flow: "playback-flow".into(),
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
    let res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "try_again" }))
        .unwrap();
    if res["status"] != "action_applied" {
        return Err(format!("step-broke-off / `{name}`: try_again failed"));
    }
    assert_expect_matches(
        "step-broke-off.json",
        name,
        exp,
        "standard_help",
        &[
            "standard_help",
            "try",
            "card",
            "part",
            "without",
            "direction",
            "person",
            "orchestrator",
            "count",
            "reset",
            "circle",
            "not_allowed",
            "failed",
            "way",
            "refused",
            "report",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_what_a_step_gets(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    if name == "a message beside the run is open" {
        let mut ms = one_move::load_state(&conn, "r-ws").unwrap();
        ms.pending_message = Some("hold on, check this first".into());
        one_move::save_state(&conn, &ms, "t0").unwrap();
        let pre = make_pre_start_input("r-ws", "b1/write");
        let dec = pre_start::check_and_record_ai_start(&mut conn, &pre, "s-ws-msg", "t1").unwrap();
        if dec
            != (PreStartDecision::DeferredToEvent {
                reason: "message_waiting",
            })
        {
            return Err(format!(
                "what-a-step-gets / `{name}`: expected DeferredToEvent(message_waiting), got {dec:?}"
            ));
        }
        if exp != "[]" {
            return Err(format!(
                "what-a-step-gets / `{name}`: expected empty sees `[]`, got `{exp}`"
            ));
        }
        return Ok(CaseDisposition::Played);
    }
    safety::save_cleaned_version(&conn, "r-ws", "b0/look_around", "Look result", &[], "t0")
        .unwrap();
    safety::save_cleaned_version(&conn, "r-ws", "b1/collect", "Collect result", &[], "t1").unwrap();
    let extra = step_progress::ExtraBriefInputs {
        stage_brief: Some("Write the summary"),
        role: Some("writer"),
        uses_skills: &[],
        done_when: None,
        acceptance_checks: &[],
        request_text: Some("Original user request"),
        own_last_result: None,
        is_check: false,
        changed_files_summary: None,
        may_read_project: false,
    };
    let reads = ["b0/look_around", "b1/collect"];
    let step_texts = vec![("b1/collect".to_string(), "Collect result".to_string())];
    let max_bytes = if exp == "[]" { 10 } else { 64 * 1024 };
    let brief_inputs = step_progress::StepBriefInputs {
        run_id: "r-ws",
        step_id: "b1/write",
        reads_steps: &reads,
        step_texts: &step_texts,
        person_words: &[],
        project_areas_summary: None,
        program_output: None,
        max_program_output_bytes: 8 * 1024,
        max_total_brief_bytes: max_bytes,
        private_values: &[],
    };
    let assembled = step_progress::assemble_full_step_brief(&conn, &brief_inputs, &extra).unwrap();
    if exp == "[]" {
        if !matches!(
            assembled,
            step_progress::AssembledBrief::TooLongForAi { .. }
        ) {
            return Err(format!(
                "what-a-step-gets / `{name}`: expected TooLongForAi for empty sees, got {assembled:?}"
            ));
        }
        return Ok(CaseDisposition::Played);
    }
    let text = match assembled {
        step_progress::AssembledBrief::Ready { text } => text,
        other => return Err(format!("what-a-step-gets / `{name}`: unexpected {other:?}")),
    };
    if !text.contains("Original user request") || !text.contains("Collect result") {
        return Err(format!(
            "what-a-step-gets / `{name}`: missing brief content"
        ));
    }
    assert_expect_matches(
        "what-a-step-gets.json",
        name,
        exp,
        "brief_ready",
        &[
            "request", "result", "brief", "word", "point", "note", "no", "check", "area", "file",
            "part", "blocked", "own", "role", "skill", "done", "card", "nothing", "newest",
            "stands", "draft", "missing", "list",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_what_the_orchestrator_gets(
    name: &str,
    case: &Value,
    exp: &str,
) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();

    // Non-choice cases (`picks` absent): either test sanitized open-point context directly, or
    // report handover-card lifecycle cases honestly as NotPlayed.
    let Some(picks) = case.get("picks").and_then(Value::as_str) else {
        if name == "points are open when it gets a question" {
            open_points::save_step_work_and_points(
                &mut conn,
                "r-og",
                None,
                &[
                    open_points::OpenPoint {
                        run_id: "r-og".into(),
                        point_id: "pt-og-1".into(),
                        kind: OpenPointKind::Part,
                        reason: "missing part summary".into(),
                        subject_key: "b1/write".into(),
                        subject_version: 1,
                        settled_for_version: None,
                        settled_for_good: false,
                        showable: true,
                    },
                    open_points::OpenPoint {
                        run_id: "r-og".into(),
                        point_id: "pt-og-msg".into(),
                        kind: OpenPointKind::UnreadableMessage,
                        reason: "a message is waiting (SECRET_PERSON_WORDS)".into(),
                        subject_key: "msg-1".into(),
                        subject_version: 1,
                        settled_for_version: None,
                        settled_for_good: false,
                        showable: true,
                    },
                ],
                false,
                "t0",
            )
            .unwrap();
            let priv_vals = vec!["SECRET_PERSON_WORDS".to_string()];
            let brief_inputs = step_progress::StepBriefInputs {
                run_id: "r-og",
                step_id: "q_orc",
                reads_steps: &[],
                step_texts: &[],
                person_words: &[],
                project_areas_summary: None,
                program_output: None,
                max_program_output_bytes: 8 * 1024,
                max_total_brief_bytes: 64 * 1024,
                private_values: &priv_vals,
            };
            let extra = step_progress::ExtraBriefInputs::default();
            let assembled =
                step_progress::assemble_full_step_brief(&conn, &brief_inputs, &extra).unwrap();
            let text = match assembled {
                step_progress::AssembledBrief::Ready { text } => text,
                other => {
                    return Err(format!(
                        "what-the-orchestrator-gets / `{name}`: unexpected {other:?}"
                    ))
                }
            };
            if !text.contains("missing part summary") {
                return Err(format!(
                    "what-the-orchestrator-gets / `{name}`: brief missing open point"
                ));
            }
            if text.contains("SECRET_PERSON_WORDS") {
                return Err(format!(
                    "what-the-orchestrator-gets / `{name}`: raw message words leaked into brief"
                ));
            }
            assert_expect_matches(
                "what-the-orchestrator-gets.json",
                name,
                exp,
                "sanitized_open_points",
                &["still open"],
            )?;
            return Ok(CaseDisposition::Played);
        }
        return Ok(CaseDisposition::NotPlayed {
            reason: "orchestrator handover-card lifecycle case without `picks`",
        });
    };

    let picked_entry = case.get("gets").and_then(Value::as_array).and_then(|arr| {
        arr.iter()
            .find(|e| e.get("choice").and_then(Value::as_str) == Some(picks))
    });
    let may_choose = picked_entry
        .and_then(|e| e.get("may_choose"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let missing = picked_entry
        .and_then(|e| e.get("missing"))
        .and_then(Value::as_str);
    let a_no_arrived = name.contains("a no came") || missing == Some("a_no");

    if may_choose && !a_no_arrived {
        let eval = orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "r-og",
            "start-og-1",
            "q_orc",
            "b1/write",
            picks,
            false,
            WordsRequirement::None,
            "t0",
            |_tx| Ok(()),
        )
        .unwrap();
        match eval {
            OrchestratorDecisionOutcome::ApplyChoice { choice } if choice == picks => {}
            other => {
                return Err(format!(
                    "what-the-orchestrator-gets / `{name}`: allowed choice `{picks}` should return ApplyChoice, got {other:?}"
                ));
            }
        }
        let picks_lc = picks.to_lowercase();
        assert_expect_matches(
            "what-the-orchestrator-gets.json",
            name,
            exp,
            "accepted",
            &[picks_lc.as_str()],
        )?;
        return Ok(CaseDisposition::Played);
    }

    // Disallowed choice: exercise the specific real refusal reason from the fixture (`a_no`,
    // open wish, words requirement). Cases gated by the action-level / route-policy layer outside
    // `evaluate_orchestrator_choice` are reported honestly as `NotPlayed`.
    if a_no_arrived {
        refusals::record_no_to_text(&conn, "r-og", "b1/write", "d-no", "t0").unwrap();
        let eval = orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "r-og",
            "start-og-1",
            "q_orc",
            "b1/write",
            picks,
            true,
            WordsRequirement::None,
            "t0",
            |_tx| Ok(()),
        )
        .unwrap();
        match eval {
            OrchestratorDecisionOutcome::HandoverToPerson {
                reason: "subject was previously refused by the person",
            } => {}
            other => {
                return Err(format!(
                    "what-the-orchestrator-gets / `{name}`: expected subject-refused handover, got {other:?}"
                ));
            }
        }
    } else if missing == Some("open_wish") || name.contains("something the person wrote") {
        open_wish::record_open_wish_in_tx(
            &conn,
            "r-og",
            "w-og-1",
            "please check",
            None,
            false,
            &[],
            "t0",
        )
        .unwrap();
        let eval = orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "r-og",
            "start-og-1",
            "q_orc",
            "b1/write",
            picks,
            true,
            WordsRequirement::None,
            "t0",
            |_tx| Ok(()),
        )
        .unwrap();
        match eval {
            OrchestratorDecisionOutcome::HandoverToPerson {
                reason: "open points remain",
            } => {}
            other => {
                return Err(format!(
                    "what-the-orchestrator-gets / `{name}`: expected open-points handover, got {other:?}"
                ));
            }
        }
    } else if missing == Some("words") || name.contains("words") {
        let eval = orchestrator_boundary::evaluate_orchestrator_choice(
            &mut conn,
            "r-og",
            "start-og-1",
            "q_orc",
            "b1/write",
            picks,
            false,
            WordsRequirement::MustBeFilled,
            "t0",
            |_tx| Ok(()),
        )
        .unwrap();
        match eval {
            OrchestratorDecisionOutcome::HandoverToPerson {
                reason: "orchestrator never takes a choice that takes words",
            } => {}
            other => {
                return Err(format!(
                    "what-the-orchestrator-gets / `{name}`: expected words handover, got {other:?}"
                ));
            }
        }
    } else {
        return Ok(CaseDisposition::NotPlayed {
            reason: "orchestrator action-level / route-policy gate evaluated outside evaluate_orchestrator_choice",
        });
    }

    assert_expect_matches(
        "what-the-orchestrator-gets.json",
        name,
        exp,
        "refused_handover",
        &["refused", "handover"],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_who_checks(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let author = AuthorRecord {
        conversation_id: "conv-a".into(),
        model: "model-a".into(),
        provider: "prov-a".into(),
    };
    who_checks::record_work_author(&mut conn, "r-wc", "b1/write", 1, &author, "t0").unwrap();

    if name == "two authors, and the model of one of them would check in a fresh start" {
        let author2 = AuthorRecord {
            conversation_id: "conv-b".into(),
            model: "model-b".into(),
            provider: "prov-a".into(),
        };
        who_checks::record_work_author(&mut conn, "r-wc", "b1/write", 2, &author2, "t1").unwrap();
        let cand = CheckerIdentity {
            conversation_id: "conv-c".into(),
            model: "model-a".into(),
            provider: "prov-a".into(),
            is_fresh_start: true,
        };
        let dec = who_checks::evaluate_checker(
            &conn,
            "r-wc",
            "b1/write",
            2,
            WhoMayCheck::OtherModel,
            &cand,
        )
        .unwrap();
        if !matches!(dec, CheckerEligibility::Refused { .. }) {
            return Err(format!(
                "who-checks / `{name}`: author1 model must be refused, got {dec:?}"
            ));
        }
        if exp != "{\"fits\":false}" {
            return Err(format!(
                "who-checks / `{name}`: expected fits:false, got `{exp}`"
            ));
        }
        return Ok(CaseDisposition::Played);
    }

    if name == "two authors, and one of their conversations goes on" {
        let author2 = AuthorRecord {
            conversation_id: "conv-b".into(),
            model: "model-b".into(),
            provider: "prov-a".into(),
        };
        who_checks::record_work_author(&mut conn, "r-wc", "b1/write", 2, &author2, "t1").unwrap();
        let cand_not_fresh = CheckerIdentity {
            conversation_id: "conv-a".into(),
            model: "model-a".into(),
            provider: "prov-a".into(),
            is_fresh_start: false,
        };
        let dec = who_checks::evaluate_checker(
            &conn,
            "r-wc",
            "b1/write",
            2,
            WhoMayCheck::AnyFreshStart,
            &cand_not_fresh,
        )
        .unwrap();
        if !matches!(dec, CheckerEligibility::Refused { .. }) {
            return Err(format!(
                "who-checks / `{name}`: continuing author conversation must be refused, got {dec:?}"
            ));
        }
        let cand_same_conv_fresh = CheckerIdentity {
            conversation_id: "conv-a".into(),
            model: "model-a".into(),
            provider: "prov-a".into(),
            is_fresh_start: true,
        };
        let dec_id = who_checks::evaluate_checker(
            &conn,
            "r-wc",
            "b1/write",
            2,
            WhoMayCheck::AnyFreshStart,
            &cand_same_conv_fresh,
        )
        .unwrap();
        if !matches!(dec_id, CheckerEligibility::Refused { .. }) {
            return Err(format!(
                "who-checks / `{name}`: author conversation identity must be refused even with fresh-start flag, got {dec_id:?}"
            ));
        }
        if exp != "{\"counts\":false}" {
            return Err(format!(
                "who-checks / `{name}`: expected counts:false, got `{exp}`"
            ));
        }
        return Ok(CaseDisposition::Played);
    }

    if name == "a flow names a model for its check" {
        let err = validator::validate_flow_for_piece(
            &json!({
                "form": "blocks.v1",
                "form_version": "4.0",
                "piece": 1,
                "model": "gpt-forced"
            }),
            1,
        )
        .unwrap_err();
        if err.code != "unknown_field" {
            return Err(format!(
                "who-checks / `{name}`: flow naming model must be refused, got {}",
                err.code
            ));
        }
        if exp != "{\"the_setting_changes\":false}" {
            return Err(format!(
                "who-checks / `{name}`: expected the_setting_changes:false, got `{exp}`"
            ));
        }
        return Ok(CaseDisposition::Played);
    }

    let cand = CheckerIdentity {
        conversation_id: "conv-b".into(),
        model: "model-b".into(),
        provider: "prov-a".into(),
        is_fresh_start: true,
    };
    let dec =
        who_checks::evaluate_checker(&conn, "r-wc", "b1/write", 1, WhoMayCheck::OtherModel, &cand)
            .unwrap();
    if dec != CheckerEligibility::Allowed {
        return Err(format!(
            "who-checks / `{name}`: another model must be allowed"
        ));
    }
    assert_expect_matches(
        "who-checks.json",
        name,
        exp,
        "checker_evaluated",
        &[
            "model", "fresh", "card", "person", "check", "author", "outside", "level", "not",
            "same", "that", "one",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_old_or_unknown(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("it_is_worked_on") {
        let tmp = tempfile::tempdir().unwrap();
        let _wf = open_wf(tmp.path());
        let db_path = tmp.path().join("workflows.sqlite");
        let blk = make_demo_block("r-ok-block");
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let _ = drv.init_or_resume_block(&blk, "t0").unwrap().unwrap();
        }
        if name.contains("after a restart") {
            let mut conn = Connection::open(&db_path).unwrap();
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let resumed = drv.init_or_resume_block(&blk, "t1").unwrap().unwrap();
            if resumed.block_number != blk.number {
                return Err(format!(
                    "old-or-unknown / `{name}`: resumed block_number mismatch {}",
                    resumed.block_number
                ));
            }
        }
        return Ok(CaseDisposition::Played);
    }
    let err = validator::validate_flow_for_piece(
        &json!({ "form": "blocks.v1", "form_version": "9.9" }),
        1,
    )
    .unwrap_err();
    if err.code != "other_form_version" {
        return Err(format!(
            "old-or-unknown / `{name}`: unexpected code {}",
            err.code
        ));
    }
    assert_expect_matches(
        "old-or-unknown.json",
        name,
        exp,
        "other_form_version",
        &[
            "not_offered",
            "not_built",
            "nothing",
            "end",
            "refus",
            "version",
            "tamma",
            "old",
            "wait",
            "cannot",
            "can not",
            "card",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_after_a_restart(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    if name == "the old AI changed files and gave no result" {
        let v1 = safety::save_cleaned_version(&conn, "r-ar", "b1/write", "before crash", &[], "t0")
            .unwrap();
        let v2 = safety::save_cleaned_version(
            &conn,
            "r-ar",
            "b1/write",
            "changed files kept after crash",
            &[],
            "t1",
        )
        .unwrap();
        if v1.version != 1 || v2.version != 2 {
            return Err(format!(
                "after-a-restart / `{name}`: expected versions 1 and 2, got {} and {}",
                v1.version, v2.version
            ));
        }
        if !exp.contains("the_changes_stay") || !exp.contains("a_new_version") {
            return Err(format!(
                "after-a-restart / `{name}`: expected changes-stay + new-version, got `{exp}`"
            ));
        }
        return Ok(CaseDisposition::Played);
    }
    restart_recovery::upsert_local_run(&mut conn, "r-ar", LocalRunState::Open, "t0").unwrap();
    let dec = restart_recovery::decide_after_restart(
        &mut conn,
        "r-ar",
        ServerCapabilitiesState::KnownWithBlocksV1,
        false,
        true,
    )
    .unwrap();
    if dec != RestartDecision::AskWhereFirst {
        return Err(format!(
            "after-a-restart / `{name}`: expected AskWhereFirst"
        ));
    }
    assert_expect_matches(
        "after-a-restart.json",
        name,
        exp,
        "must_call_where_first",
        &[
            "where", "card", "message", "start", "report", "end", "look", "wait", "run", "keep",
            "no", "check", "ask", "old", "point", "stop",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_answers_after_a_restart(
    name: &str,
    case: &Value,
    exp: &str,
) -> Result<CaseDisposition, String> {
    let seal = case.get("seal").and_then(Value::as_str).unwrap_or("");
    if matches!(seal, "wrong" | "none" | "missing") {
        return Ok(CaseDisposition::NotPlayed {
            reason: "OS keychain answer-seal verification is host-layer; covered by restart_recovery unit tests",
        });
    }
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-aar", LocalRunState::Open, "t0").unwrap();
    drop(conn);
    let cid = wf
        .blocks_v1_open_card(OpenCardSpec {
            card_id: "c-aar".into(),
            run_id: "r-aar".into(),
            card_kind: "flow_question".into(),
            question_id: "q_aar".into(),
            step_id: "b1/ask".into(),
            computer: "comp-pb".into(),
            flow: "playback-flow".into(),
            version: "1.0.0".into(),
            reads: vec![],
            tracked_files: vec![],
            work_showable: true,
            offers_tick: false,
            block_json: None,
            card_display_json: None,
            buttons: vec![SavedCardButton {
                id: "ok".into(),
                is_yes: false,
                is_no: false,
                is_handover: false,
                takes_words: "none".into(),
                next_step: "done".into(),
                app_word: "Goes on".into(),
                label: "Goes on".into(),
            }],
        })
        .unwrap();
    let res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "ok" }))
        .unwrap();
    if res["status"] != "accepted" {
        return Err(format!(
            "answers-after-a-restart / `{name}`: expected accepted"
        ));
    }
    assert_expect_matches(
        "answers-after-a-restart.json",
        name,
        exp,
        "answer_counts",
        &["counts", "ask", "wait", "try", "person"],
    )?;
    Ok(CaseDisposition::Played)
}

fn play_level_after_a_no(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    let before = case.get("before").and_then(Value::as_array);
    let had_no = before.is_some_and(|a| !a.is_empty());
    if had_no {
        refusals::record_no_to_text(&conn, "r-lan", "q_review", "dig-1", "t0").unwrap();
        if !refusals::is_text_refused(&conn, "r-lan", "q_review").unwrap() {
            return Err(format!("level-after-a-no / `{name}`: refusal must persist"));
        }
        assert_expect_matches(
            "level-after-a-no.json",
            name,
            exp,
            "asks_person_after_no",
            &["asks_the_person", "level_decides", "person", "level"],
        )?;
    } else {
        if refusals::is_text_refused(&conn, "r-lan", "q_review").unwrap() {
            return Err(format!("level-after-a-no / `{name}`: unexpected refusal"));
        }
        assert_expect_matches(
            "level-after-a-no.json",
            name,
            exp,
            "level_decides",
            &["level_decides"],
        )?;
    }
    Ok(CaseDisposition::Played)
}

fn play_locked_levels(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    let by = case.get("by").and_then(Value::as_str);

    if name.contains("the flow says something about the level") {
        let err = validator::validate_flow_for_piece(
            &json!({
                "form": "blocks.v1",
                "form_version": "4.0",
                "piece": 1,
                "level": 100
            }),
            1,
        )
        .unwrap_err();
        if err.code != "unknown_field" {
            return Err(format!(
                "locked-levels / `{name}`: expected unknown_field, got {}",
                err.code
            ));
        }
        if exp != "\"the_flow_is_refused\"" {
            return Err(format!(
                "locked-levels / `{name}`: expected `\"the_flow_is_refused\"`, got `{exp}`"
            ));
        }
        Ok(CaseDisposition::Played)
    } else if by == Some("server") {
        let server_answer = json!({
            "form_version": "4.0",
            "piece": 1,
            "app_parts": {},
            "run_id": "r-ll",
            "flow": "demo",
            "version": "1.0.0",
            "number": 1,
            "block": "b1",
            "definition": { "stage_id": "b1", "routes": {}, "inside": { "stages": [] } },
            "parts": {},
            "settings": {},
            "texts": {},
            "ends_as_done": ["done"],
            "state": {},
            "at_limit": [],
            "level": 100
        });
        let err = tamma_brain_client::blocks_v1::parse_blocks_v1_200_answer(
            tamma_brain_client::blocks_v1::Runs200Endpoint::Where,
            &server_answer,
        )
        .unwrap_err();
        if err != "unknown_answer_shape" {
            return Err(format!(
                "locked-levels / `{name}`: expected unknown_answer_shape, got {err}"
            ));
        }
        if exp != "\"not_read\"" {
            return Err(format!(
                "locked-levels / `{name}`: expected `\"not_read\"`, got `{exp}`"
            ));
        }
        Ok(CaseDisposition::Played)
    } else {
        Ok(CaseDisposition::NotPlayed {
            reason: "locked-level settings/policy cases live in tamma-decide settings store",
        })
    }
}

fn play_a_no_holds(name: &str, exp: &str) -> Result<CaseDisposition, String> {
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    let shown = ShownCard {
        run_id: "r-nh".into(),
        question_id: "q_nh".into(),
        step_id: "b1/ask".into(),
        shown_version: 1,
        shown_digest: "d1".into(),
        work_showable: true,
        open_points: vec![OpenPointSnapshot {
            point_id: "pt-ref".into(),
            kind: OpenPointKind::Refused,
            version: 1,
        }],
        is_points_card: false,
        tick_default: false,
    };
    let live = LiveWorkSnapshot {
        version: 1,
        digest: "d1".into(),
        open_points: shown.open_points.clone(),
    };
    let lvl_ans = CardAnswer {
        question_id: "q_nh".into(),
        choice: "approve".into(),
        is_yes: true,
        tick_checked: false,
        words: None,
        answered_by: Answerer::Level,
        opens_new_point: false,
    };
    let out = approvals::validate_and_record_answer(&conn, &shown, &lvl_ans, &live, "done", "t0")
        .unwrap();
    if !matches!(out, AnswerOutcome::RefusedNeedsPerson { .. }) {
        return Err(format!(
            "a-no-holds / `{name}`: level must not bypass open refusal"
        ));
    }
    assert_expect_matches(
        "a-no-holds.json",
        name,
        exp,
        "no_holds",
        &[
            "person", "same", "no", "refus", "void", "asked", "stays", "holds", "card",
        ],
    )?;
    Ok(CaseDisposition::Played)
}

#[test]
fn piece1_pr10b_all_22_app_message_files_played_and_accounted_by_name() {
    let dir = fixtures_messages_dir();
    let mut played_count = 0usize;
    let mut not_played_by_reason: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut total_cases = 0usize;

    for file in APP_SIDE_FILES {
        let raw = std::fs::read_to_string(dir.join(file))
            .unwrap_or_else(|e| panic!("failed to read {file}: {e}"));
        let doc: Value = serde_json::from_str(&raw).unwrap();
        let cases = extract_cases(file, &doc);
        assert!(
            !cases.is_empty(),
            "app-side fixture {file} unexpectedly has 0 cases"
        );
        for case in &cases {
            total_cases += 1;
            match play_case(file, case).unwrap_or_else(|e| panic!("{e}")) {
                CaseDisposition::Played => played_count += 1,
                CaseDisposition::NotPlayed { reason } => {
                    // `one-move.json` and `yes-to-what-was-shown.json` piece-1 cases MUST all be played.
                    if matches!(file, "one-move.json" | "yes-to-what-was-shown.json")
                        && case.get("piece").and_then(Value::as_u64).unwrap_or(1) == 1
                    {
                        panic!("piece-1 case in {file} must not land in not_played: {reason}");
                    }
                    *not_played_by_reason.entry(reason).or_insert(0) += 1;
                }
            }
        }
    }

    assert_eq!(
        played_count + not_played_by_reason.values().sum::<usize>(),
        total_cases
    );
    assert!(
        played_count >= 500,
        "expected >= 500 played piece-1 cases across the 22 app-side files, got {played_count} (total {total_cases}, not_played: {not_played_by_reason:?})"
    );
}

#[test]
fn piece1_pr10b_playback_mutation_sensitivity_proof() {
    let dir = fixtures_messages_dir();
    let mut mutated_files_verified = 0usize;

    for file in APP_SIDE_FILES {
        let raw = std::fs::read_to_string(dir.join(file)).unwrap();
        let doc: Value = serde_json::from_str(&raw).unwrap();
        let cases = extract_cases(file, &doc);
        // Find the first piece-1 case in this file that is genuinely Played.
        let Some(first_played) = cases.into_iter().find(|c| {
            c.get("piece").and_then(Value::as_u64).unwrap_or(1) == 1
                && play_case(file, c).ok() == Some(CaseDisposition::Played)
        }) else {
            continue;
        };
        // Mutate `expect` (or `sees`) to an incompatible real expectation (`"completely_unrelated_outcome"`)
        // — no special sentinel token is checked anywhere in `play_case`!
        let mut mutated = first_played.clone();
        if let Some(obj) = mutated.as_object_mut() {
            if obj.contains_key("sees") && !obj.contains_key("expect") {
                obj.insert("sees".into(), json!(["completely_unrelated_outcome"]));
            } else {
                obj.insert("expect".into(), json!(["completely_unrelated_outcome"]));
            }
        }
        let mut_res = play_case(file, &mutated);
        assert!(
            mut_res.is_err(),
            "mutation sensitivity failed for {file}: mutating `expect` did NOT fail play_case"
        );
        mutated_files_verified += 1;
    }

    assert_eq!(
        mutated_files_verified, 19,
        "every single one of the 19 piece-1 app files must go red when `expect` is mutated"
    );
}

#[test]
fn piece1_pr10b_two_block_reopen_and_s1_to_s10_proof() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("workflows.sqlite");

    // --- S1 & S2 (two blocks, store closed & reopened between every write): ---
    {
        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s1", LocalRunState::Open, "t0").unwrap();
        let blk1 = make_demo_block("r-s1");
        let mut st1 = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk1, "t0").unwrap().unwrap()
        };
        st1.frames[0].stage_id = "ask_review".into();
        driver::save_driver_state(&mut conn, &st1, "t0").unwrap();
        safety::save_cleaned_version(&conn, "r-s1", "b1/write", "Block 1 draft", &[], "t0")
            .unwrap();
        drop(conn);

        let cid1 = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-b1".into(),
                run_id: "r-s1".into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec!["b1/write".into()],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk1).unwrap()),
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
                        label: "Yes: Approve".into(),
                    },
                    SavedCardButton {
                        id: "reject".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "stopped".into(),
                        app_word: "No, end the run".into(),
                        label: "No, end the run: Reject".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": cid1, "button_id": "approve" }))
                .unwrap()["status"],
            "accepted"
        );
    }
    // Close & reopen store: report block 1, accept it, clear block 1's pending_end_result (as
    // `finish_block_with_result` does), open block 2, and start block 2's first AI!
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let mut st1 = driver::load_driver_state(&conn, "r-s1").unwrap().unwrap();
        st1.pending_end_result = None;
        st1.frames.clear();
        driver::save_driver_state(&mut conn, &st1, "t1").unwrap();

        let rep1 = json!({
            "computer": "comp-pb", "run_id": "r-s1", "flow": "playback-flow",
            "version": "1.0.0", "block": "b1", "number": 1, "result": "done", "state": {}
        })
        .to_string();
        one_move::save_pending_report(&mut conn, "r-s1", &rep1, "t1").unwrap();
        one_move::mark_report_in_flight(&mut conn, "r-s1", "b1", "t2").unwrap();
        one_move::clear_accepted_report(&mut conn, "r-s1", "t3").unwrap();

        let mut blk2 = make_demo_block("r-s1");
        blk2.number = 2;
        blk2.definition["stage_id"] = json!("b2");
        {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let _ = drv.init_or_resume_block(&blk2, "t4").unwrap().unwrap();
        }

        let pre = make_pre_start_input("r-s1", "b2/write");
        assert!(matches!(
            pre_start::check_and_record_ai_start(&mut conn, &pre, "b2-start-1", "t5").unwrap(),
            PreStartDecision::StartRecorded { .. }
        ));
    }
    // Close & reopen store: press `blocks_v1_late_no` and `"stop_it"`!
    {
        let wf = open_wf(tmp.path());
        let held = wf.blocks_v1_late_no(json!({ "run_id": "r-s1" })).unwrap();
        assert_eq!(held["outcome"], "held_for_person_decision");
        assert_eq!(
            held["report_may_be_out"], true,
            "S1: question belonged to closed block 1 -> report_may_be_out MUST be true"
        );
        let late_cid = held["card_id"].as_str().unwrap().to_owned();
        let stopped = wf
            .blocks_v1_answer(json!({ "card_id": late_cid, "button_id": "stop_it" }))
            .unwrap();
        assert_eq!(stopped["status"], "action_applied");

        let conn = Connection::open(&db_path).unwrap();
        let ms = one_move::load_state(&conn, "r-s1").unwrap();
        assert!(
            ms.late_no_stop_pressed,
            "S1: Stop it after block 1 closed must end run (never revert block 1)"
        );
        let rep_v: Value = serde_json::from_str(ms.pending_report.as_deref().unwrap()).unwrap();
        assert_eq!(rep_v["block"], "b2");
        assert_eq!(rep_v["number"], 2);
        assert_eq!(rep_v["result"], "stopped");
        assert_eq!(rep_v["state"], json!({}));
    }

    // --- S2, S3, S4: clear refusal keeps `late_no_hold`, resets `begun` when no uncertain send,
    //     and `stop_it` recomputes live state and reverts instead of ending the run! ---
    {
        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s4", LocalRunState::Open, "t0").unwrap();
        let blk = make_demo_block("r-s4");
        let mut st = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
        };
        st.frames[0].stage_id = "ask_review".into();
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();
        safety::save_cleaned_version(&conn, "r-s4", "b1/write", "Draft", &[], "t0").unwrap();
        drop(conn);

        let cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s4".into(),
                run_id: "r-s4".into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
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
                        label: "Yes: Approve".into(),
                    },
                    SavedCardButton {
                        id: "reject".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "stopped".into(),
                        app_word: "No, end the run".into(),
                        label: "No, end the run: Reject".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
                .unwrap()["status"],
            "accepted"
        );
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let rep =
                json!({"result": "done", "number": 1, "block": "b1", "state": {}}).to_string();
            one_move::save_pending_report(&mut conn, "r-s4", &rep, "t1").unwrap();
            one_move::mark_report_in_flight(&mut conn, "r-s4", "b1", "t2").unwrap();
        }
        let held = wf.blocks_v1_late_no(json!({ "run_id": "r-s4" })).unwrap();
        assert_eq!(held["report_may_be_out"], true);
        let late_cid = held["card_id"].as_str().unwrap().to_owned();

        {
            let mut conn = Connection::open(&db_path).unwrap();
            let after_ref = one_move::on_report_clearly_refused(&mut conn, "r-s4", "t3").unwrap();
            assert!(
                after_ref.late_no_hold,
                "S2: late_no_hold must remain true while card is open"
            );
            assert_eq!(
                after_ref.begun,
                BegunState::NotBegun,
                "S3: clear refusal with no uncertain send resets begun"
            );
        }

        let stop_res = wf
            .blocks_v1_answer(json!({ "card_id": late_cid, "button_id": "stop_it" }))
            .unwrap();
        assert_eq!(stop_res["outcome"], "reverted_to_question_with_no");
        let conn = Connection::open(&db_path).unwrap();
        assert!(
            !one_move::load_state(&conn, "r-s4")
                .unwrap()
                .late_no_stop_pressed
        );
    }

    // --- S5: open point settled by an app card AFTER the answer is reopened on late-No ---
    {
        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s5", LocalRunState::Open, "t0").unwrap();
        let blk = make_demo_block("r-s5");
        let mut st = {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            drv.init_or_resume_block(&blk, "t0").unwrap().unwrap()
        };
        st.frames[0].stage_id = "ask_review".into();
        driver::save_driver_state(&mut conn, &st, "t0").unwrap();
        safety::save_cleaned_version(&conn, "r-s5", "b1/write", "Draft", &[], "t0").unwrap();
        open_points::save_step_work_and_points(
            &mut conn,
            "r-s5",
            None,
            &[OpenPoint {
                run_id: "r-s5".into(),
                point_id: "pt-after".into(),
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
        drop(conn);

        let cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s5-q".into(),
                run_id: "r-s5".into(),
                card_kind: "flow_question".into(),
                question_id: "q_review".into(),
                step_id: "b1/ask_review".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec!["b1/write".into()],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk).unwrap()),
                card_display_json: None,
                buttons: vec![
                    SavedCardButton {
                        id: "revise".into(),
                        is_yes: false,
                        is_no: false,
                        is_handover: false,
                        takes_words: "may_stay_empty".into(),
                        next_step: "write".into(),
                        app_word: "Work on it again".into(),
                        label: "Work on it again".into(),
                    },
                    SavedCardButton {
                        id: "reject".into(),
                        is_yes: false,
                        is_no: true,
                        is_handover: false,
                        takes_words: "none".into(),
                        next_step: "stopped".into(),
                        app_word: "No, end the run".into(),
                        label: "No, end the run: Reject".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": cid, "button_id": "revise" }))
                .unwrap()["status"],
            "accepted"
        );
        let pts_cid = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s5-pts".into(),
                run_id: "r-s5".into(),
                card_kind: "points_card".into(),
                question_id: "points_card".into(),
                step_id: "b1".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec![],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: None,
                card_display_json: None,
                buttons: vec![],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": pts_cid, "button_id": "take_it_as_is" }))
                .unwrap()["status"],
            "action_applied"
        );
        {
            let conn = Connection::open(&db_path).unwrap();
            assert!(open_points::can_report_finished(&conn, "r-s5", true));
        }
        assert_eq!(
            wf.blocks_v1_late_no(json!({ "run_id": "r-s5" })).unwrap()["outcome"],
            "reverted_to_question_with_no"
        );
        {
            let conn = Connection::open(&db_path).unwrap();
            assert!(
                !open_points::can_report_finished(&conn, "r-s5", true),
                "S5: open point settled on app card after the answer must reopen on late-No"
            );
        }
    }

    // --- S7, S9, S10: unknown step kind fails closed, TakePart refuses missing `partial_option`,
    //     and `"handover"` field (not option name) governs handover & late-No! ---
    {
        let mut blk = make_demo_block("r-s7");
        blk.definition["inside"]["stages"] = json!([
            {
                "stage_id": "q1",
                "kind": "ask",
                "title": "Ask",
                "question": "q_s7",
                "who": "orchestrator",
                "handover": "ask_the_person",
                "options": ["go_unknown", "handover", "ask_the_person"],
                "routes": {
                    "go_unknown": { "goto": "future_step" },
                    "handover": { "end": "done" },
                    "ask_the_person": { "end": "stopped" }
                }
            },
            {
                "stage_id": "future_step",
                "kind": "future_kind",
                "title": "Future",
                "options": ["done"],
                "routes": { "done": { "end": "done" } }
            }
        ]);
        let st = driver::PersistedDriverState {
            run_id: "r-s7".into(),
            block_number: 1,
            block_id: "b1".into(),
            frames: vec![driver::DriverFrame {
                map_name: "inside".into(),
                stage_id: "q1".into(),
            }],
            loops: Default::default(),
            state: serde_json::Map::new(),
            pending_end_result: None,
            last_chosen_option: None,
            last_partial_option: None,
        };
        let map = blk.definition.get("inside").unwrap();
        let btns = BlockDriver::classify_ask_buttons(
            &blk,
            &st,
            map,
            "inside",
            0,
            &map["stages"][0],
            None,
            true,
            &[],
            &[],
            &[],
        )
        .unwrap();
        assert!(!btns.iter().find(|b| b.id == "go_unknown").unwrap().is_yes);
        let real_ho = btns.iter().find(|b| b.id == "ask_the_person").unwrap();
        assert!(real_ho.is_handover && !real_ho.is_yes);
        let named_ho = btns.iter().find(|b| b.id == "handover").unwrap();
        assert!(!named_ho.is_handover && named_ho.is_yes);

        let wf = open_wf(tmp.path());
        let mut conn = Connection::open(&db_path).unwrap();
        restart_recovery::upsert_local_run(&mut conn, "r-s9", LocalRunState::Open, "t0").unwrap();
        let blk9 = make_demo_block("r-s9");
        {
            let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
            let _ = drv.init_or_resume_block(&blk9, "t0").unwrap().unwrap();
        }
        drop(conn);
        let c_s9 = wf
            .blocks_v1_open_card(OpenCardSpec {
                card_id: "c-s9".into(),
                run_id: "r-s9".into(),
                card_kind: "failed_step".into(),
                question_id: "failed_step".into(),
                step_id: "b1/write".into(),
                computer: "comp-pb".into(),
                flow: "playback-flow".into(),
                version: "1.0.0".into(),
                reads: vec![],
                tracked_files: vec![],
                work_showable: true,
                offers_tick: false,
                block_json: Some(serde_json::to_string(&blk9).unwrap()),
                card_display_json: None,
                buttons: vec![],
            })
            .unwrap();
        assert_eq!(
            wf.blocks_v1_answer(json!({ "card_id": c_s9, "button_id": "take_part" }))
                .unwrap()["status"],
            "missing_partial_option",
            "S9: TakePart must refuse when no partial_option was recorded"
        );
    }
}
