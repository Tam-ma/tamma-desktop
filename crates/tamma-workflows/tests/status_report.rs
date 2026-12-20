//! `status.report`: #894's status-answer steps as a shared local flow. The steps are the same
//! code, called as primitives from the shipped definition; the flow owns the row limits and
//! the gather loops; a plain start of the flow, under any of its ids, is refused.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::engine::StageDef;
use tamma_workflows::shared_flows::shared_flow;
use tamma_workflows::status_answer::{GatherParams, DEFINITION_ID, LEGACY_IDS};

#[test]
fn the_shipped_flow_names_the_status_steps_and_owns_their_limits() {
    let flow = shared_flow(DEFINITION_ID).expect("status.report loads");
    assert_eq!(flow.version.to_string(), "1.0.0");
    assert_eq!(flow.deliverable.as_deref(), Some("answer"));
    let steps: Vec<(&str, &str)> = flow
        .stages
        .iter()
        .map(|s| match s {
            StageDef::Action {
                stage_id, action, ..
            } => (stage_id.as_str(), action.as_str()),
            other => panic!("not a primitive step: {other:?}"),
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("classify", "status.classify"),
            ("gather", "status.gather"),
            ("reconcile", "status.reconcile"),
            ("answer", "status.answer"),
            ("fix-stale", "status.fix_stale"),
        ]
    );
    // Every step is the read it was before (level 0); fix-stale asks per edit on its own.
    for s in &flow.stages {
        assert_eq!(s.action_key(), "fs.read", "{}", s.id());
        assert!(!s.mutating(), "{}", s.id());
    }
    let StageDef::Action { params, .. } = &flow.stages[1] else {
        unreachable!()
    };
    let rows: GatherParams = serde_json::from_value(params.clone()).unwrap();
    // The shipped defaults are the ceilings: nothing reads less than before.
    assert_eq!(rows, GatherParams::CEILINGS);
    for trigger in ["chat-request", "overview-request", "person-request"] {
        assert!(flow.triggers[trigger].each_start_runs, "{trigger}");
    }
}

#[test]
fn a_flow_asking_for_more_rows_than_the_ceilings_gets_the_ceilings() {
    let ask = GatherParams {
        task_rows: 1_000_000,
        run_rows: 0,
        ..GatherParams::CEILINGS
    }
    .clamped();
    assert_eq!(ask.task_rows, GatherParams::CEILINGS.task_rows);
    // Never zero rows: a source is always read.
    assert_eq!(ask.run_rows, 1);
}

#[test]
fn a_plain_start_is_refused_under_every_id_the_flow_has_had() {
    let h = Harness::new();
    let wf = h.open();
    for id in std::iter::once(DEFINITION_ID).chain(LEGACY_IDS) {
        let err = wf
            .workflow_start(
                json!({"definition_id": id, "project_id": "p", "issue_id": "i", "input": {"question": "Is it done?"}}),
                "local:test",
            )
            .unwrap_err();
        assert_eq!(
            err.stable_code(),
            Some("WORKFLOW.SHARED_FLOW.START"),
            "{id}"
        );
    }
}

#[test]
fn the_overview_runs_the_shared_flow() {
    let h = Harness::new();
    let wf = h.open();
    let out = wf
        .workflow_status_answer(json!({"project_id": "p"}), "local:test")
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap();
    let run = common::status(&wf, id);
    assert_eq!(run["definition_id"], DEFINITION_ID, "{run}");
    assert_eq!(run["status"], "completed");
    assert_eq!(out["computed_check_ok"], true, "{out}");
}

#[test]
fn each_person_request_is_its_own_run_with_its_own_question() {
    let h = Harness::new();
    let wf = h.open();
    let root = h.base.join("shop");
    std::fs::create_dir_all(&root).unwrap();
    wf.set_registered_project_folder(std::sync::Arc::new(move |_| Ok(Some(root.clone()))));
    let ask = |question: &str| -> Value {
        wf.shared_flow_run(
            json!({
                "flow_id": DEFINITION_ID,
                "project_id": "p",
                "trigger": "person-request",
                "input": {"question": question, "trigger": "forged"},
                "wait": true,
            }),
            "local:test",
        )
        .unwrap()
    };
    let first = ask("Is the login fix done?");
    let second = ask("Is the billing page done?");
    assert_ne!(first["workflow_id"], second["workflow_id"]);
    assert_eq!(first["skipped"], false);
    for (out, subject) in [(&first, "login"), (&second, "billing")] {
        let run = common::status(&wf, out["workflow_id"].as_str().unwrap());
        assert_eq!(run["status"], "completed", "{run}");
        let classified = run["outputs"]["classify"].to_string();
        assert!(classified.contains(subject), "{classified}");
    }
}
