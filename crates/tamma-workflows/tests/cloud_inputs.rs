//! A Tamma AI issue cycle's steps run on this computer: each step's output is kept here (the
//! server has only its hash), and every later step gets what its role needs from it. One test
//! per role; each fails when the role ran without a needed input the run had.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::cloud_inputs::CloudStep;
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::Workflows;

const CANARY: &str = "CANARY_CLOUD_PLAN_TEXT_4471";

#[derive(Debug, Default)]
struct Cloud(Mutex<Option<WorkflowRow>>);

impl tamma_workflows::service::CloudPlanner for Cloud {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
    fn start(&self, workflow: &WorkflowRow, _playbook: &str) -> tamma_workflows::Result<String> {
        *self.0.lock().unwrap() = Some(workflow.clone());
        Ok("cell-run-1".into())
    }
    fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
        // The steps below run against the row the stage started with.
        Ok("completed".into())
    }
    fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
}

fn cycle() -> (Harness, Workflows, WorkflowRow) {
    cycle_with_context(Value::Null)
}

fn cycle_with_context(context: Value) -> (Harness, Workflows, WorkflowRow) {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let cloud = Arc::new(Cloud::default());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.workflow_start(
        json!({
            "definition_id": "tamma-ai.issue-to-pr",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "brief": "Add a greeting.",
            "title": "Add greeting",
            "context": context,
        }),
        "local:test",
    )
    .unwrap();
    let row = cloud
        .0
        .lock()
        .unwrap()
        .clone()
        .expect("the cloud stage started");
    (h, wf, row)
}

fn step<'a>(role: &'a str, stage: &'a str, seq: u32) -> CloudStep<'a> {
    CloudStep {
        role,
        stage_id: stage,
        step_seq: seq,
        run_id: "cell-run-1",
        live_turn_id: None,
        diff: None,
        checks: None,
    }
}

fn kinds_of(h: &Harness, role: &str) -> Vec<Vec<String>> {
    h.events_of(tamma_workflows::inputs::EVENT)
        .iter()
        .filter(|e| e["role"] == role)
        .map(|e| {
            e["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["kind"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

fn has(kinds: &[String], want: &[&str]) {
    for w in want {
        assert!(kinds.iter().any(|k| k == w), "missing {w}: {kinds:?}");
    }
}

#[test]
fn the_planner_gets_the_request() {
    let (h, wf, row) = cycle();
    let text = wf
        .cloud_turn_inputs(&row, &step("planner", "plan", 1))
        .unwrap();
    assert!(text.contains("Add a greeting."));
    has(&kinds_of(&h, "architect")[0], &["request"]);
    assert_eq!(
        h.events_of(tamma_workflows::inputs::EVENT)[0]["brainRole"],
        "planner"
    );
}

#[test]
fn the_tester_gets_the_plan_kept_from_the_planning_step() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "planner", "plan", 1, CANARY)
        .unwrap();
    let text = wf
        .cloud_turn_inputs(&row, &step("tester", "spec", 2))
        .unwrap();
    assert!(text.contains(CANARY));
    has(&kinds_of(&h, "tester")[0], &["request", "plan"]);
    // The clarify summary is not a plan.
    let (h2, wf2, row2) = cycle();
    wf2.keep_cloud_output(&row2, "planner", "clarify", 1, "summary")
        .unwrap();
    wf2.cloud_turn_inputs(&row2, &step("tester", "spec", 2))
        .unwrap();
    assert!(!kinds_of(&h2, "tester")[0].iter().any(|k| k == "plan"));
}

#[test]
fn the_implementer_gets_the_plan_the_test_spec_and_the_review_it_answers() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "planner", "plan", 1, "the plan")
        .unwrap();
    wf.keep_cloud_output(&row, "tester", "spec", 2, "the spec")
        .unwrap();
    wf.keep_cloud_output(&row, "implementer", "build", 3, "built")
        .unwrap();
    wf.keep_cloud_output(
        &row,
        "reviewer",
        "review",
        4,
        r#"{"verdict":"request_changes"}"#,
    )
    .unwrap();
    let text = wf
        .cloud_turn_inputs(&row, &step("implementer", "build", 5))
        .unwrap();
    assert!(
        text.contains("the plan") && text.contains("the spec") && text.contains("request_changes")
    );
    has(
        &kinds_of(&h, "developer")[0],
        &["request", "plan", "test_spec", "review_history"],
    );
    assert_eq!(
        h.events_of(tamma_workflows::inputs::EVENT)[0]["brainRole"],
        "implementer"
    );
}

#[test]
fn an_implementer_after_its_own_change_does_not_answer_an_older_review() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "reviewer", "review", 1, "old")
        .unwrap();
    wf.keep_cloud_output(&row, "implementer", "build", 2, "fixed")
        .unwrap();
    wf.cloud_turn_inputs(&row, &step("implementer", "build", 3))
        .unwrap();
    assert!(!kinds_of(&h, "developer")[0]
        .iter()
        .any(|k| k == "review_history"));
}

#[test]
fn the_repairer_gets_the_change_and_the_check_output() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "planner", "plan", 1, "the plan")
        .unwrap();
    let mut s = step("repairer", "repair", 2);
    s.diff = Some("diff --git a/x b/x\n+fn x() {}\n");
    s.checks = Some("test x ... FAILED");
    let text = wf.cloud_turn_inputs(&row, &s).unwrap();
    assert!(text.contains("+fn x() {}") && text.contains("test x ... FAILED"));
    has(
        &kinds_of(&h, "developer")[0],
        &["request", "plan", "diff", "checks"],
    );
    assert_eq!(
        h.events_of(tamma_workflows::inputs::EVENT)[0]["brainRole"],
        "repairer"
    );
}

#[test]
fn the_reviewer_gets_the_change_the_checks_and_its_previous_review() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "planner", "plan", 1, "the plan")
        .unwrap();
    wf.keep_cloud_output(&row, "reviewer", "review", 2, "issue A open")
        .unwrap();
    let mut s = step("reviewer", "review", 3);
    s.diff = Some("diff --git a/x b/x\n");
    s.checks = Some("ok");
    let text = wf.cloud_turn_inputs(&row, &s).unwrap();
    assert!(text.contains("issue A open") && text.contains("Tamma ran the checks itself"));
    has(
        &kinds_of(&h, "reviewer")[0],
        &["request", "plan", "diff", "checks", "review_history"],
    );
}

#[test]
fn kept_outputs_and_their_text_never_reach_events() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "planner", "plan", 1, CANARY)
        .unwrap();
    wf.cloud_turn_inputs(&row, &step("tester", "spec", 2))
        .unwrap();
    let events: Vec<Value> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.payload.clone())
        .collect();
    for e in events {
        let s = e.to_string();
        assert!(!s.contains(CANARY) && !s.contains("Add a greeting."), "{s}");
    }
}

#[test]
fn cloud_steps_get_local_supplied_context_and_read_updates_after_cloud_start() {
    let (h, wf, row) = cycle_with_context(json!({"summary": "Local context from start."}));
    assert_eq!(row.params["brief"], "Add a greeting.");
    let initial = wf
        .cloud_turn_inputs(&row, &step("planner", "plan", 1))
        .unwrap();
    assert!(initial.contains("<tamma-supplied-context untrusted=\"true\">"));
    assert!(initial.contains("Local context from start."));
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE workflows SET outputs = json_set(outputs, '$.supplied_context', json(?2)) WHERE workflow_id = ?1",
        rusqlite::params![row.workflow_id, json!({"summary":"Updated context on this computer."}).to_string()],
    ).unwrap();
    let updated = wf
        .cloud_turn_inputs(&row, &step("planner", "plan", 2))
        .unwrap();
    assert!(updated.contains("Updated context on this computer."));
    for kinds in kinds_of(&h, "architect") {
        has(&kinds, &["request", "supplied_context"]);
    }
}

#[test]
fn cloud_input_events_record_actual_stage_id_separately_from_policy_key_and_role() {
    let (h, wf, row) = cycle();
    wf.cloud_turn_inputs(&row, &step("planner", "plan", 1))
        .unwrap();
    wf.cloud_turn_inputs(&row, &step("reviewer", "review", 2))
        .unwrap();

    let events = h.events_of(tamma_workflows::inputs::EVENT);
    let plan = events
        .iter()
        .find(|e| e["stage_id"] == "plan")
        .unwrap_or_else(|| panic!("expected stage_id == \"plan\": {events:#?}"));
    assert_eq!(plan["stage_key"], "planner", "{plan}");
    assert_eq!(plan["role"], "architect", "{plan}");
    assert_eq!(plan["brainRole"], "planner", "{plan}");

    let review = events
        .iter()
        .find(|e| e["stage_id"] == "review")
        .unwrap_or_else(|| panic!("expected stage_id == \"review\": {events:#?}"));
    assert_eq!(review["stage_key"], "reviewer", "{review}");
    assert_eq!(review["role"], "reviewer", "{review}");
    assert_eq!(review["brainRole"], "reviewer", "{review}");
}
