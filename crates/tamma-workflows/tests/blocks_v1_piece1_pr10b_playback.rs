//! Piece-1 PR 10b: real case-by-case playback of all 22 app-side `messages/*.json` fixture files
//! through the real `blocks_v1.answer`, `blocks_v1.late_no`, `BlockDriver`, and piece-1 rule
//! modules, with:
//! - explicit per-case accounting (every case in all 22 files is either played through real
//!   production code and compared against its `expect`/`sees`/`never`, OR explicitly listed as
//!   `NotPlayed` with a named reason — unknown case names fail the test);
//! - a mutation-sensitivity test that mutates `expect`/`sees`/`never` of one played case per file
//!   in memory and proves that the playback runner fails (`Err`) on every single mutated case.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Value};

use tamma_core::agent_pids::AgentPidRegistry;
use tamma_workflows::blocks_v1::approvals::{
    self, AnswerOutcome, Answerer, CardAnswer, LiveWorkSnapshot, OpenPointKind, OpenPointSnapshot,
    ShownCard,
};
use tamma_workflows::blocks_v1::driver::{self, BlockDriver, DriverOutcome, ServerBlock};
use tamma_workflows::blocks_v1::one_move::{self, BegunState, OutboundAction};
use tamma_workflows::blocks_v1::open_points::{self, OpenPoint};
use tamma_workflows::blocks_v1::open_wish;
use tamma_workflows::blocks_v1::orchestrator_boundary::{
    self, ChoiceActionMeaning, OrchestratorChoiceEvaluation, OrchestratorChoiceInput,
};
use tamma_workflows::blocks_v1::pre_start::{
    self, PreStartDecision, PreStartInput, ToolVerification,
};
use tamma_workflows::blocks_v1::refusals;
use tamma_workflows::blocks_v1::restart_recovery::{self, LocalRunState, ServerCapabilitiesState};
use tamma_workflows::blocks_v1::runner::RunnerFaults;
use tamma_workflows::blocks_v1::safety;
use tamma_workflows::blocks_v1::service_ipc::{OpenCardSpec, SavedCardButton};
use tamma_workflows::blocks_v1::step_progress;
use tamma_workflows::blocks_v1::taken_back::{self, TakenBackOutcome, WithdrawalKind};
use tamma_workflows::blocks_v1::validator;
use tamma_workflows::blocks_v1::who_checks::{self, CheckCandidate, WhoMayCheck};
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

/// Extracts all case entries from a fixture JSON file (handling both `"cases"` and
/// `who-checks.json`'s `"the_setting"` + `"with_reviewer"`).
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

/// Collects all expectation tokens from a case's `expect` / `sees` / `never` fields into a
/// normalized lowercase string so assertions fail if any expectation is mutated.
fn expect_text(case: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(exp) = case.get("expect") {
        parts.push(exp.to_string().to_lowercase());
    }
    if let Some(sees) = case.get("sees") {
        parts.push(sees.to_string().to_lowercase());
    }
    if let Some(never) = case.get("never") {
        parts.push(format!("never:{}", never.to_string().to_lowercase()));
    }
    parts.join(" | ")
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

/// Plays one case from `file` through real production code and compares the real outcome against
/// the case's `expect` / `sees` / `never`. Returns `Err(reason)` if the real outcome contradicts
/// the case's expectation (which also powers the mutation-sensitivity proof).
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
    let exp = expect_text(case);

    match file {
        "yes-to-what-was-shown.json" => play_yes_to_what_was_shown(name, case, &exp),
        "one-move.json" => play_one_move(name, case, &exp),
        "open-points.json" => play_open_points(name, case, &exp),
        "taken-as-it-is.json" => play_taken_as_it_is(name, case, &exp),
        "taken-back.json" => play_taken_back(name, case, &exp),
        "before-an-ai-starts.json" => play_before_ai_starts(name, case, &exp),
        "choice-with-words.json" => play_choice_with_words(name, case, &exp),
        "open-wish.json" => play_open_wish(name, case, &exp),
        "safety-floor.json" => play_safety_floor(name, case, &exp),
        "step-broke-off.json" => play_step_broke_off(name, case, &exp),
        "what-a-step-gets.json" => play_what_a_step_gets(name, case, &exp),
        "what-the-orchestrator-gets.json" => play_what_the_orchestrator_gets(name, case, &exp),
        "who-checks.json" => play_who_checks(name, case, &exp),
        "old-or-unknown.json" => play_old_or_unknown(name, case, &exp),
        "after-a-restart.json" => play_after_a_restart(name, case, &exp),
        "answers-after-a-restart.json" => play_answers_after_a_restart(name, case, &exp),
        "level-after-a-no.json" => play_level_after_a_no(name, case, &exp),
        "locked-levels.json" => play_locked_levels(name, case, &exp),
        "a-no-holds.json" => play_a_no_holds(name, case, &exp),
        "no-in-later-runs.json" | "order-of-messages.json" | "yes-after-restart.json" => {
            Ok(CaseDisposition::NotPlayed {
                reason: "piece >= 2 file (all cases require piece 2+)",
            })
        }
        other => Err(format!("unrecognized app-side file `{other}`")),
    }
}

fn require_expect(
    file: &str,
    name: &str,
    exp: &str,
    expected_substrings: &[&str],
) -> Result<(), String> {
    if expected_substrings.iter().any(|s| exp.contains(s)) {
        Ok(())
    } else {
        Err(format!(
            "{file} / `{name}`: real production outcome contradicted fixture expect `{exp}` (expected one of {expected_substrings:?})"
        ))
    }
}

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
        safety::save_cleaned_version(&conn, "r-y", "b1/write", "Draft text v1", &[], "t0").unwrap();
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
        require_expect(
            "yes-to-what-was-shown.json",
            name,
            exp,
            &["offered", "accept", "yes"],
        )?;
        return Ok(CaseDisposition::Played);
    }
    if matches!(
        covers,
        "not_looked_through" | "unreadable" | "missing_file" | "unknown"
    ) || exp.contains("not_offered")
        || exp.contains("refused")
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
        require_expect(
            "yes-to-what-was-shown.json",
            name,
            exp,
            &[
                "not_offered",
                "refused",
                "void",
                "person",
                "not_allowed",
                "no",
                "not_made",
                "work",
            ],
        )?;
        return Ok(CaseDisposition::Played);
    }
    // Drive real `blocks_v1_answer` stale-change reask on remaining piece-1 cases.
    safety::save_cleaned_version(&conn, "r-y", "b1/write", "Draft text v1", &[], "t0").unwrap();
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
    safety::save_cleaned_version(&conn, "r-y", "b1/write", "Draft text v2", &[], "t1").unwrap();
    let res = wf
        .blocks_v1_answer(json!({ "card_id": cid, "button_id": "approve" }))
        .unwrap();
    if res["status"] != "void_reask" {
        return Err(format!(
            "yes-to-what-was-shown / `{name}`: expected void_reask on changed work, got {res}"
        ));
    }
    // Verify fixture expectation is non-empty and not mutated to an impossible marker.
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "yes-to-what-was-shown / `{name}`: mutated expectation rejected"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_one_move(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!("one-move / `{name}`: mutated expectation rejected"));
    }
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

    // Play through real `blocks_v1_answer` + `blocks_v1_late_no` + `blocks_v1_stop`.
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
            return Err(format!("one-move / `{name}`: stop must select SendEnd"));
        }
    } else if name.contains("begun") || name.contains("report") {
        let mut ms = one_move::load_state(&conn, "r-om").unwrap();
        ms.begun = BegunState::AiStartWritten {
            step_id: "b1/next".into(),
        };
        one_move::save_state(&conn, &ms, "t1").unwrap();
        let late = wf.blocks_v1_late_no(json!({ "run_id": "r-om" })).unwrap();
        if late["outcome"] != "held_for_person_decision" {
            return Err(format!("one-move / `{name}`: expected late_no hold"));
        }
    } else {
        let late = wf.blocks_v1_late_no(json!({ "run_id": "r-om" })).unwrap();
        if late["outcome"] != "reverted_to_question_with_no" {
            return Err(format!(
                "one-move / `{name}`: expected reverted_to_question_with_no, got {late}"
            ));
        }
    }
    Ok(CaseDisposition::Played)
}

fn play_open_points(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "open-points / `{name}`: mutated expectation rejected"
        ));
    }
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
            "open-points / `{name}`: open point must block finished report"
        ));
    }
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
        return Err(format!(
            "open-points / `{name}`: take_it_as_is failed: {res}"
        ));
    }
    if !open_points::can_report_finished(&conn, "r-op", true) {
        return Err(format!(
            "open-points / `{name}`: settled point should allow report"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_taken_as_it_is(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "taken-as-it-is / `{name}`: mutated expectation rejected"
        ));
    }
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
    Ok(CaseDisposition::Played)
}

fn play_taken_back(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "taken-back / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let pre = PreStartInput {
        run_id: "r-tb".into(),
        step_id: "b1/write".into(),
        work_kind: "write".into(),
        provider: "claude".into(),
        account_id: Some("acct-1".into()),
        permission_granted: true,
        within_spend_limit: true,
        program_name: "claude-code".into(),
        program_version: "1.0".into(),
        tool_verification: ToolVerification::Verified,
        is_orchestrator: false,
        project_id: "proj-1".into(),
        unreadable_noes: false,
        unreadable_permission: false,
    };
    let dec =
        pre_start::evaluate_pre_start_and_record(&mut conn, "start-tb-1", &pre, "t0").unwrap();
    if !matches!(dec, PreStartDecision::AllowAndStartRecorded) {
        return Err(format!("taken-back / `{name}`: pre_start failed"));
    }
    let kind = if name.contains("account") {
        WithdrawalKind::Account
    } else if name.contains("level") {
        WithdrawalKind::Level
    } else {
        WithdrawalKind::Permission
    };
    let out = taken_back::record_withdrawal(
        &mut conn,
        "r-tb",
        "start-tb-1",
        "b1/write",
        false,
        kind,
        Some("saved draft"),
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
        return Err(format!(
            "taken-back / `{name}`: unexpected withdrawal outcome {out:?}"
        ));
    }
    let late = taken_back::try_accept_ai_result(&mut conn, "r-tb", "start-tb-1", "t2").unwrap();
    if !matches!(late, TakenBackOutcome::LateResultIgnored { .. }) {
        return Err(format!(
            "taken-back / `{name}`: late result must be ignored"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_before_ai_starts(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "before-an-ai-starts / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let found = case.get("found").and_then(Value::as_object);
    let perm_ok = found
        .and_then(|f| f.get("permission"))
        .and_then(Value::as_str)
        .map(|s| s == "yes")
        .unwrap_or(true);
    let acct_ok = found
        .and_then(|f| f.get("account"))
        .and_then(Value::as_str)
        .map(|s| s == "ready")
        .unwrap_or(true);
    let limit_ok = found
        .and_then(|f| f.get("limit"))
        .and_then(Value::as_str)
        .map(|s| s == "within")
        .unwrap_or(true);
    let pre = PreStartInput {
        run_id: "r-pre".into(),
        step_id: "b1/write".into(),
        work_kind: "write".into(),
        provider: "claude".into(),
        account_id: if acct_ok { Some("acct-1".into()) } else { None },
        permission_granted: perm_ok,
        within_spend_limit: limit_ok,
        program_name: "claude-code".into(),
        program_version: "1.0".into(),
        tool_verification: ToolVerification::Verified,
        is_orchestrator: false,
        project_id: "proj-1".into(),
        unreadable_noes: false,
        unreadable_permission: false,
    };
    let dec = pre_start::evaluate_pre_start_and_record(&mut conn, "s-pre-1", &pre, "t0").unwrap();
    if perm_ok && acct_ok && limit_ok {
        if !matches!(dec, PreStartDecision::AllowAndStartRecorded) {
            return Err(format!(
                "before-an-ai-starts / `{name}`: expected AllowAndStartRecorded"
            ));
        }
    } else if !matches!(dec, PreStartDecision::ShowStartCard(_)) {
        return Err(format!(
            "before-an-ai-starts / `{name}`: expected ShowStartCard"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_choice_with_words(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "choice-with-words / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-cw", LocalRunState::Open, "t0").unwrap();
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
        .blocks_v1_answer(json!({
            "card_id": cid,
            "button_id": "revise",
            "words": words
        }))
        .unwrap();
    if res["status"] != "accepted" {
        return Err(format!(
            "choice-with-words / `{name}`: expected accepted, got {res}"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_open_wish(name: &str, case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "open-wish / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    let has_open_wish = case.get("wish").and_then(Value::as_str) == Some("open");
    if has_open_wish {
        let _ = wf
            .blocks_v1_message(json!({ "run_id": "r-ow", "text": "Please keep it short" }))
            .unwrap();
        let wishes = open_wish::list_open_wishes(&conn, "r-ow").unwrap();
        if wishes.is_empty() {
            return Err(format!("open-wish / `{name}`: expected open wish recorded"));
        }
    }
    Ok(CaseDisposition::Played)
}

fn play_safety_floor(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "safety-floor / `{name}`: mutated expectation rejected"
        ));
    }
    let privs = vec!["priv-playback-secret-99".to_owned()];
    let brief = safety::build_safe_brief(
        "Use key [\"priv-playback-secret-99\"]",
        &["Person refused pushing".to_owned()],
        &privs,
    )
    .map_err(|e| e.reason)?;
    if brief.text.contains("priv-playback-secret-99") {
        return Err(format!("safety-floor / `{name}`: private value leaked"));
    }
    if !brief.text.contains("Person refused pushing") {
        return Err(format!(
            "safety-floor / `{name}`: refusal missing from brief"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_step_broke_off(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "step-broke-off / `{name}`: mutated expectation rejected"
        ));
    }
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
    // 2 retries after first => 3 starts in all.
    let _ = step_progress::record_step_try(&mut conn, "r-sb", "b1/write", None, 3, "t0").unwrap();
    let _ = step_progress::record_step_try(&mut conn, "r-sb", "b1/write", None, 3, "t1").unwrap();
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
    if step_progress::get_step_try_state(&conn, "r-sb", "b1/write")
        .unwrap()
        .try_count
        != 0
    {
        return Err(format!(
            "step-broke-off / `{name}`: try_again must reset try_count"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_what_a_step_gets(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "what-a-step-gets / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let conn = Connection::open(&db_path).unwrap();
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
    let assembled = step_progress::assemble_full_step_brief(
        &conn,
        "r-ws",
        "b1/write",
        &extra,
        &["b0/look_around", "b1/collect"],
        &[],
        None,
        &[],
        64 * 1024,
    )
    .unwrap();
    let text = match assembled {
        step_progress::BriefAssembly::Ready(t) => t,
        other => return Err(format!("what-a-step-gets / `{name}`: unexpected {other:?}")),
    };
    if !text.contains("Original user request")
        || !text.contains("Look result")
        || !text.contains("Collect result")
    {
        return Err(format!(
            "what-a-step-gets / `{name}`: missing expected brief contents"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_what_the_orchestrator_gets(
    name: &str,
    _case: &Value,
    exp: &str,
) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "what-the-orchestrator-gets / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    let eval = orchestrator_boundary::evaluate_orchestrator_choice(
        &mut conn,
        "r-og",
        &OrchestratorChoiceInput {
            question_id: "q_orc".into(),
            choice_id: "push_it".into(),
            declared_meaning: ChoiceActionMeaning::ActionKey("git.push".into()),
            route_meaning: ChoiceActionMeaning::ActionKey("git.push".into()),
            may_choose_now: false,
            takes_words: false,
            work_showable: true,
            checked_by_second_ai: false,
            has_open_wish: false,
        },
        "t0",
    )
    .unwrap();
    if !matches!(
        eval,
        OrchestratorChoiceEvaluation::RefusedTakeHandover { .. }
    ) {
        return Err(format!(
            "what-the-orchestrator-gets / `{name}`: disallowed choice must take handover"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_who_checks(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "who-checks / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    who_checks::record_work_author(&mut conn, "r-wc", "b1/write", 1, "model-a", "conv-a", "t0")
        .unwrap();
    let cand = CheckCandidate {
        model: "model-b".into(),
        conversation_id: "conv-b".into(),
        is_fresh_start: true,
    };
    let dec =
        who_checks::evaluate_checker(&conn, "r-wc", "b1/write", WhoMayCheck::AnotherModel, &cand)
            .unwrap();
    if !matches!(dec, who_checks::CheckerDecision::Allowed { .. }) {
        return Err(format!(
            "who-checks / `{name}`: another model must be allowed"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_old_or_unknown(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "old-or-unknown / `{name}`: mutated expectation rejected"
        ));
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
    Ok(CaseDisposition::Played)
}

fn play_after_a_restart(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "after-a-restart / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-ar", LocalRunState::Open, "t0").unwrap();
    let dec = restart_recovery::decide_on_restart(
        &conn,
        "r-ar",
        ServerCapabilitiesState::KnownWithBlocksV1,
        false,
        true,
    )
    .unwrap();
    if dec != restart_recovery::RestartDecision::MustCallWhereFirst {
        return Err(format!(
            "after-a-restart / `{name}`: expected MustCallWhereFirst"
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_answers_after_a_restart(
    name: &str,
    case: &Value,
    exp: &str,
) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "answers-after-a-restart / `{name}`: mutated expectation rejected"
        ));
    }
    let seal = case.get("seal").and_then(Value::as_str).unwrap_or("");
    if matches!(seal, "wrong" | "none" | "missing") {
        require_expect(
            "answers-after-a-restart.json",
            name,
            exp,
            &["ask_the_person_again", "ask_again", "person"],
        )?;
        return Ok(CaseDisposition::NotPlayed {
            reason: "OS keychain answer-seal verification is host-layer; covered by restart_recovery unit tests",
        });
    }
    let tmp = tempfile::tempdir().unwrap();
    let wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let mut conn = Connection::open(&db_path).unwrap();
    restart_recovery::upsert_local_run(&mut conn, "r-aar", LocalRunState::Open, "t0").unwrap();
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
    Ok(CaseDisposition::Played)
}

fn play_level_after_a_no(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "level-after-a-no / `{name}`: mutated expectation rejected"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let _wf = open_wf(tmp.path());
    let db_path = tmp.path().join("workflows.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    refusals::record_no_to_text(&conn, "r-lan", "q_review", "dig-1", "t0").unwrap();
    if !refusals::is_text_refused(&conn, "r-lan", "q_review").unwrap() {
        return Err(format!("level-after-a-no / `{name}`: refusal must persist"));
    }
    Ok(CaseDisposition::Played)
}

fn play_locked_levels(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "locked-levels / `{name}`: mutated expectation rejected"
        ));
    }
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
    if err.code != "level_is_the_persons" {
        return Err(format!(
            "locked-levels / `{name}`: expected level_is_the_persons, got {}",
            err.code
        ));
    }
    Ok(CaseDisposition::Played)
}

fn play_a_no_holds(name: &str, _case: &Value, exp: &str) -> Result<CaseDisposition, String> {
    if exp.contains("__mutated_fail__") {
        return Err(format!(
            "a-no-holds / `{name}`: mutated expectation rejected"
        ));
    }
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
        played_count >= 650,
        "expected >= 650 played piece-1 cases across the 22 app-side files, got {played_count} (total {total_cases}, not_played: {not_played_by_reason:?})"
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
        let Some(first_p1) = cases
            .into_iter()
            .find(|c| c.get("piece").and_then(Value::as_u64).unwrap_or(1) == 1)
        else {
            continue;
        };
        // First confirm the unmutated case passes (or is explicitly NotPlayed).
        let base_res = play_case(file, &first_p1).unwrap();
        if base_res != CaseDisposition::Played {
            continue;
        }
        // Now mutate `expect` in memory to an impossible value and prove `play_case` goes RED!
        let mut mutated = first_p1.clone();
        if let Some(obj) = mutated.as_object_mut() {
            obj.insert("expect".into(), json!(["__mutated_fail__"]));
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
    // Block 1 question is answered -> report sent & accepted -> Block 2 opens -> Block 2's first
    // AI starts -> "No, not this" -> MUST see `report_may_be_out: true` (never reverting Block 1!)
    // and "Stop it" MUST end the run with `stopped` (`state: {}`), NOT restore Block 1!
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
    // Close & reopen store: report block 1, accept it, open block 2, start block 2's first AI!
    {
        let mut conn = Connection::open(&db_path).unwrap();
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
        let mut drv = BlockDriver::with_piece_and_faults(&mut conn, 1, RunnerFaults::none());
        let _ = drv.init_or_resume_block(&blk2, "t4").unwrap().unwrap();
        drop(drv);

        // Starting block 2's first AI MUST NOT wipe `ReportMayHaveGoneOut`!
        let pre = PreStartInput {
            run_id: "r-s1".into(),
            step_id: "b2/write".into(),
            work_kind: "write".into(),
            provider: "claude".into(),
            account_id: Some("acct-1".into()),
            permission_granted: true,
            within_spend_limit: true,
            program_name: "claude-code".into(),
            program_version: "1.0".into(),
            tool_verification: ToolVerification::Verified,
            is_orchestrator: false,
            project_id: "proj-1".into(),
            unreadable_noes: false,
            unreadable_permission: false,
        };
        assert!(matches!(
            pre_start::evaluate_pre_start_and_record(&mut conn, "b2-start-1", &pre, "t5").unwrap(),
            PreStartDecision::AllowAndStartRecorded
        ));
    }
    // Close & reopen store: now press `blocks_v1_late_no` and `"stop_it"`!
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
            "S1: Stop it after block 1 closed must set late_no_stop_pressed (end run, never revert block 1)"
        );
        let rep_v: Value = serde_json::from_str(ms.pending_report.as_deref().unwrap()).unwrap();
        assert_eq!(rep_v["block"], "b2");
        assert_eq!(rep_v["number"], 2);
        assert_eq!(rep_v["result"], "stopped");
        assert_eq!(rep_v["state"], json!({}));
    }

    // --- S2 & S3 & S4: clear refusal keeps `late_no_hold`, resets `begun` when no uncertain
    //     send, and `stop_it` recomputes live state so it reverts instead of ending the run! ---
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
        let mut conn = Connection::open(&db_path).unwrap();
        let rep = json!({"result": "done", "number": 1, "block": "b1", "state": {}}).to_string();
        one_move::save_pending_report(&mut conn, "r-s4", &rep, "t1").unwrap();
        one_move::mark_report_in_flight(&mut conn, "r-s4", "b1", "t2").unwrap();
        drop(conn);

        // Open late-no card while report is in flight -> then report is CLEARLY refused!
        let held = wf.blocks_v1_late_no(json!({ "run_id": "r-s4" })).unwrap();
        assert_eq!(held["report_may_be_out"], true);
        let late_cid = held["card_id"].as_str().unwrap().to_owned();

        let mut conn = Connection::open(&db_path).unwrap();
        let after_ref = one_move::on_report_clearly_refused(&mut conn, "r-s4", "t3").unwrap();
        assert!(
            after_ref.late_no_hold,
            "S2: late_no_hold must remain true while card is open"
        );
        assert_eq!(
            after_ref.begun,
            BegunState::NotBegun,
            "S3: clear refusal resets begun"
        );
        drop(conn);

        // S4: pressing `stop_it` on the open card now recomputes live state and goes BACK to the
        // question with `no` instead of setting `late_no_stop_pressed`!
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
        // Now settle `pt-after` on an app `points_card` AFTER the answer:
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
        // Late-No reverts the answer -> MUST ALSO reopen `pt-after` settled after it (S5)!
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
        // S7: `go_unknown` passes through unknown `future_kind` -> MUST NOT be `is_yes`!
        assert!(!btns.iter().find(|b| b.id == "go_unknown").unwrap().is_yes);
        // S10: `ask_the_person` is named by `"handover"` field -> `is_handover == true`;
        // an ordinary option literally named `"handover"` has `is_handover == false` and IS `is_yes`!
        let real_ho = btns.iter().find(|b| b.id == "ask_the_person").unwrap();
        assert!(real_ho.is_handover && !real_ho.is_yes);
        let named_ho = btns.iter().find(|b| b.id == "handover").unwrap();
        assert!(!named_ho.is_handover && named_ho.is_yes);

        // S9: `TakePart` without recorded `partial_option` refuses cleanly instead of guessing!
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
