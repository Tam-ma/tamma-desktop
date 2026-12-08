//! The implement stage's stop rule (#251): an implementer that cannot do the task replies
//! `{"needsPerson": "…"}`. Tamma asks the person, as it does for the document-producing
//! stages, and runs the step again with their answer, instead of treating the reply as an
//! empty change the fix rounds then try to repair.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{TokenUsage, TurnOutcome};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::ports::{
    HubAgent, ImplementPhase, ImplementRequest, Implementer, NEEDS_PERSON, PERSON_ANSWERED,
    PERSON_ASKED,
};

const QUESTION: &str = "Which currency should invoice totals use?";

fn adl(wf: &tamma_workflows::Workflows, repo: &Path) -> Value {
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-251",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "test_command": ["cargo", "test"],
            "brief": "Correct invoice totals.",
            "title": "Fix invoice totals",
        }),
        "local:test",
    )
    .unwrap()
}

fn asks_first(h: &Harness, repo: &Path) -> (tamma_workflows::Workflows, String) {
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    h.implementer.ask_next(QUESTION);
    let run = adl(&wf, repo);
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    (wf, id)
}

#[test]
fn a_stop_reply_asks_the_person_instead_of_running_the_checks_on_an_empty_change() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id) = asks_first(&h, &repo);
    let run = status(&wf, &id);
    assert_eq!(run["status"], "waiting", "{run}");
    // One implement turn: no fix rounds, no tests run on the empty change.
    assert_eq!(h.implementer.calls().len(), 1);
    assert!(h.runner.calls().is_empty(), "{:?}", h.runner.calls());
    let implement = &run["outputs"]["implement"];
    assert_eq!(implement["pending_question"]["question"], QUESTION, "{run}");
    assert!(implement["red"].is_null(), "{run}");
    assert!(implement["fixes"].is_null(), "{run}");

    let task = pending_task(&wf, &id);
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["title"], "Implementation needs your answer", "{task}");
    assert!(
        task["summary"].as_str().unwrap().contains(QUESTION),
        "{task}"
    );
    assert!(h
        .events_of("WORKFLOW.LIFECYCLE.ESCALATED")
        .iter()
        .any(|e| e["outcome"] == "NeedsPerson" && e["stage_id"] == "implement"));

    // Driving again before the answer keeps waiting and asks the implementer nothing.
    wf.drive(&id).unwrap();
    assert_eq!(h.implementer.calls().len(), 1);
    assert_eq!(status(&wf, &id)["status"], "waiting");
}

#[test]
fn the_answer_reruns_the_step_with_the_question_and_answer_and_the_run_finishes() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id) = asks_first(&h, &repo);
    let task = pending_task(&wf, &id);
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Use EUR, rounded to cents."}),
    );
    let run = status(&wf, &id);
    common::assert_ended(&run);

    let calls = h.implementer.calls();
    let phases: Vec<ImplementPhase> = calls.iter().map(|c| c.phase).collect();
    assert_eq!(
        &phases[..3],
        &[
            ImplementPhase::Red,
            ImplementPhase::Red,
            ImplementPhase::Green
        ],
        "{phases:?}"
    );
    assert!(calls[0].person_notes.is_empty());
    let notes = vec![
        format!("{PERSON_ASKED}{QUESTION}"),
        format!("{PERSON_ANSWERED}Use EUR, rounded to cents."),
    ];
    // Every turn after the answer carries it.
    for call in &calls[1..] {
        assert_eq!(call.person_notes, notes, "{:?}", call.phase);
        let prompt = call.render_prompt();
        assert!(prompt.contains("Use EUR, rounded to cents."), "{prompt}");
        assert!(prompt.contains("<tamma-person-answers untrusted=\"true\">"));
    }
    let implement = &run["outputs"]["implement"];
    assert!(implement["pending_question"].is_null(), "{run}");
    assert_eq!(implement["person_questions"], 1, "{run}");
    assert!(implement["head"].is_string(), "{run}");
}

#[test]
fn approving_without_words_tells_the_implementer_to_go_ahead() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id) = asks_first(&h, &repo);
    let task = pending_task(&wf, &id);
    respond(&wf, &task, "accept", json!({}));
    common::assert_ended(&status(&wf, &id));
    let calls = h.implementer.calls();
    assert_eq!(
        calls[1].person_notes.last().unwrap(),
        &format!("{PERSON_ANSWERED}Approved. Proceed with your proposed resolution.")
    );
}

#[test]
fn a_second_question_is_asked_again_and_both_answers_reach_the_step() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id) = asks_first(&h, &repo);
    h.implementer.ask_next("Should refunds count?");
    let task = pending_task(&wf, &id);
    respond(&wf, &task, "request_revision", json!({"feedback": "EUR."}));
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let task = pending_task(&wf, &id);
    assert!(
        task["summary"]
            .as_str()
            .unwrap()
            .contains("Should refunds count?"),
        "{task}"
    );
    respond(&wf, &task, "request_revision", json!({"feedback": "No."}));
    common::assert_ended(&status(&wf, &id));
    let calls = h.implementer.calls();
    assert_eq!(
        calls[2].person_notes.len(),
        4,
        "{:?}",
        calls[2].person_notes
    );
    assert_eq!(calls[2].person_notes[3], format!("{PERSON_ANSWERED}No."));
}

#[test]
fn rejecting_the_question_stops_the_run() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id) = asks_first(&h, &repo);
    let task = pending_task(&wf, &id);
    respond(&wf, &task, "reject", json!({}));
    let run = status(&wf, &id);
    assert_ne!(run["status"], "completed", "{run}");
    assert_ne!(run["status"], "waiting", "{run}");
    assert_eq!(h.implementer.calls().len(), 1);
    assert!(h.forge.performed().is_empty());
}

#[test]
fn a_normal_report_runs_as_before() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let run = adl(&wf, &repo);
    common::assert_ended(&run);
    let calls = h.implementer.calls();
    assert!(calls.iter().all(|c| c.person_notes.is_empty()));
    let implement = &run["outputs"]["implement"];
    assert!(implement["pending_question"].is_null(), "{run}");
    assert!(implement["person_questions"].is_null(), "{run}");
    assert!(implement["red"]["summary"].is_string(), "{run}");
}

fn request(worktree: &Path, phase: ImplementPhase) -> ImplementRequest {
    serde_json::from_value(json!({
        "project_id": "proj",
        "workflow_id": "wf-1",
        "worktree_path": worktree,
        "phase": phase,
        "plan": {"summary": "Plan."},
        "attempt": 0,
    }))
    .unwrap()
}

#[test]
fn every_implement_prompt_closes_with_the_stop_rule() {
    for phase in [
        ImplementPhase::Red,
        ImplementPhase::Green,
        ImplementPhase::Fix,
    ] {
        let prompt = request(Path::new("."), phase).render_prompt();
        assert!(
            prompt.contains(&format!("{{\"{NEEDS_PERSON}\": ")),
            "{phase:?}: {prompt}"
        );
        assert!(!prompt.contains("tamma-person-answers"), "{phase:?}");
    }
}

fn scripted_turn(output: &str) -> TurnOutcome {
    TurnOutcome {
        output: output.into(),
        native_thread_id: Some("native-1".into()),
        usage: TokenUsage::default(),
        reported_cost_micros: None,
        headers: Vec::new(),
        usage_id: None,
        model: Some("m".into()),
        usage_reported: None,
        usage_from_session_log: false,
        single_request: true,
        tool_activity: false,
    }
}

fn hub_agent(dir: &Path) -> (HubAgent, Arc<ScriptedFactory>) {
    let factory = ScriptedFactory::new();
    let mut config = HubConfig::new(dir.join("providers"));
    config.factory = factory.clone();
    config.clock = Arc::new(SystemClock);
    config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "a", "driver": "claude", "account": "a@example.com",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        }))
        .unwrap(),
    )
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({"chain": {
            "id": "implementer", "scope": {"role": "implementer"},
            "entries": [{"instance_id": "a", "model": "m"}],
        }}))
        .unwrap(),
    )
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    (HubAgent::new(hub, turns), factory)
}

#[test]
fn the_hub_implementer_reads_a_stop_reply_as_a_question_without_a_report_repair() {
    let dir = tempfile::tempdir().unwrap();
    let (agent, factory) = hub_agent(dir.path());
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = tamma_core::paths::canonicalize(&worktree).unwrap();
    factory.account("a").next_turn(scripted_turn(&format!(
        r#"{{"{NEEDS_PERSON}": " {QUESTION} "}}"#
    )));
    let report = agent
        .implement(&request(&worktree, ImplementPhase::Green))
        .unwrap();
    assert_eq!(report.needs_person.as_deref(), Some(QUESTION));
    assert!(report.changed_files.is_empty());
    assert!(!report.derived);
    let requests = factory.account("a").requests();
    assert_eq!(requests.len(), 1, "no report follow-up: {requests:#?}");
    assert!(requests[0].input.contains(NEEDS_PERSON));
}

#[test]
fn the_hub_implementer_still_parses_a_normal_report() {
    let dir = tempfile::tempdir().unwrap();
    let (agent, factory) = hub_agent(dir.path());
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = tamma_core::paths::canonicalize(&worktree).unwrap();
    factory.account("a").next_turn(scripted_turn(
        r#"{"changed_files":["src/invoice.rs"],"summary":"Totals in cents."}"#,
    ));
    let report = agent
        .implement(&request(&worktree, ImplementPhase::Green))
        .unwrap();
    assert_eq!(report.needs_person, None);
    assert_eq!(report.changed_files, ["src/invoice.rs"]);
    assert_eq!(report.summary, "Totals in cents.");
    assert_eq!(factory.account("a").requests().len(), 1);
}
