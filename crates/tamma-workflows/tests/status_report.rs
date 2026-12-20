//! `status.report`: #894's status-answer steps as a shared local flow. The steps are the same
//! code, called as primitives from the shipped definition; the flow owns the row limits and
//! the gather loops; a plain start of the flow, under any of its ids, is refused.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::engine::StageDef;
use tamma_workflows::shared_flows::{load, load_for_engine, primitive, shared_flow};
use tamma_workflows::status_answer::{
    AnswerParams, GatherParams, DEFINITION_ID, LEGACY_IDS, MAX_LOOP_BACKS,
};

const SHIPPED: &str = include_str!("../flows/status.report/1.0.0.json");

/// The shipped definition with `edit` applied, as text.
fn edited(edit: impl FnOnce(&mut Value)) -> String {
    let mut flow: Value = serde_json::from_str(SHIPPED).unwrap();
    edit(&mut flow);
    flow.to_string()
}

/// Why loading `text` as `status.report` was refused.
fn refused(text: &str) -> String {
    let loaded = load(&[(DEFINITION_ID, text)]);
    assert!(loaded.flows.is_empty(), "{:?}", loaded.flows);
    loaded.broken[0].reason.clone()
}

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
    let StageDef::Action { params, .. } = &flow.stages[3] else {
        unreachable!()
    };
    let answer: AnswerParams = serde_json::from_value(params.clone()).unwrap();
    // Two loop-backs, three gathers at most: as before the flow.
    assert_eq!(answer.max_gather_loops, MAX_LOOP_BACKS);
    assert_eq!(MAX_LOOP_BACKS, 2);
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
fn a_plain_start_of_the_flow_is_refused() {
    let h = Harness::new();
    let wf = h.open();
    let err = wf
        .workflow_start(
            json!({"definition_id": DEFINITION_ID, "project_id": "p", "issue_id": "i", "input": {"question": "Is it done?"}}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("WORKFLOW.SHARED_FLOW.START"));
}

#[test]
fn a_start_under_an_old_id_starts_the_flow_and_says_which_id_it_came_under() {
    let h = Harness::new();
    let wf = h.open();
    for alias in LEGACY_IDS {
        let run = wf
            .workflow_start(
                json!({"definition_id": alias, "project_id": "p", "input": {"question": "Is the login fix done?"}}),
                "local:test",
            )
            .unwrap();
        assert_eq!(run["definition_id"], DEFINITION_ID, "{alias}: {run}");
        assert_eq!(run["status"], "completed", "{alias}: {run}");
        let id = run["workflow_id"].as_str().unwrap();
        let started: Vec<Value> = h
            .events_of("WORKFLOW.RUN.STARTED")
            .into_iter()
            .filter(|e| e["workflow_id"] == id)
            .collect();
        assert_eq!(started.len(), 1, "{alias}");
        assert_eq!(started[0]["started_as"], alias, "{}", started[0]);
        // A start through the person's own request, like any other.
        assert_eq!(started[0]["origin"], "direct");
    }
    // A start under the flow's own id records no alias.
    let out = wf
        .shared_flow_run(
            json!({"flow_id": DEFINITION_ID, "project_id": "p", "trigger": "person-request",
                   "input": {"question": "Is it done?"}, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap();
    let started = h
        .events_of("WORKFLOW.RUN.STARTED")
        .into_iter()
        .find(|e| e["workflow_id"] == id)
        .unwrap();
    assert!(started.get("started_as").is_none(), "{started}");
}

#[test]
fn an_engine_one_build_refuses_the_flow_by_name() {
    let loaded = load_for_engine(&[(DEFINITION_ID, SHIPPED)], 1);
    assert!(loaded.flows.is_empty());
    assert_eq!(
        loaded.broken[0].reason,
        "status.report 1.0.0 needs engine >=2; this engine is 1"
    );
    // This build runs it.
    assert_eq!(load(&[(DEFINITION_ID, SHIPPED)]).flows.len(), 1);
}

#[test]
fn a_flow_whose_deliverable_is_not_a_step_is_refused() {
    let text = edited(|f| f["deliverable"] = json!("reply"));
    assert_eq!(refused(&text), "the deliverable reply is not a step");
}

#[test]
fn a_flow_with_its_status_steps_out_of_order_is_refused() {
    // Each swap puts a step before the one whose output it reads.
    for (a, b, why) in [
        (0, 1, "status.gather must come after status.classify"),
        (1, 2, "status.reconcile must come after status.gather"),
        (2, 3, "status.answer must come after status.reconcile"),
        (3, 4, "status.fix_stale must come after status.answer"),
    ] {
        let text = edited(|f| f["stages"].as_array_mut().unwrap().swap(a, b));
        assert_eq!(refused(&text), why);
    }
    // A step missing altogether is the same mistake.
    let text = edited(|f| {
        f["stages"].as_array_mut().unwrap().remove(1);
    });
    assert_eq!(
        refused(&text),
        "status.reconcile must come after status.gather"
    );
}

#[test]
fn a_flow_that_names_its_steps_otherwise_runs_the_same() {
    let h = Harness::new();
    let wf = h.open();
    let names = ["ask", "read", "weigh", "reply", "tidy"];
    let text = edited(|f| {
        for (stage, name) in f["stages"].as_array_mut().unwrap().iter_mut().zip(names) {
            stage["stage_id"] = json!(name);
        }
        f["deliverable"] = json!("reply");
    });
    let flows = load(&[(DEFINITION_ID, &text)]);
    assert!(flows.broken.is_empty(), "{:?}", flows.broken);
    let out = wf
        .shared_flow_run_in(
            &flows,
            json!({"flow_id": DEFINITION_ID, "project_id": "p", "trigger": "person-request",
                   "input": {"question": "Is the login fix done?"}, "wait": true}),
            "local:test",
        )
        .unwrap();
    let run = common::status(&wf, out["workflow_id"].as_str().unwrap());
    assert_eq!(run["status"], "completed", "{run}");
    let outputs = &run["outputs"];
    // Each step found the one before it by what it does, not by its name.
    assert!(outputs["ask"].to_string().contains("login"), "{outputs}");
    assert!(outputs["read"]["sources_checked"].is_array(), "{outputs}");
    assert_eq!(outputs["reply"]["computed_check"]["ok"], true, "{outputs}");
    assert!(outputs["reply"]["reply"].is_string(), "{outputs}");
    assert!(outputs["tidy"].is_object(), "{outputs}");
    for old in ["classify", "gather", "reconcile", "answer", "fix-stale"] {
        assert!(outputs.get(old).is_none(), "{old}: {outputs}");
    }
    // The status primitives declare no outcomes, and their steps give none.
    for name in names {
        assert!(outputs[name].get("outcome").is_none(), "{name}: {outputs}");
    }
    for p in [
        "status.classify",
        "status.gather",
        "status.reconcile",
        "status.answer",
        "status.fix_stale",
    ] {
        assert!(primitive(p).unwrap().outcomes.is_empty(), "{p}");
    }
}

#[test]
fn the_overview_runs_the_shared_flow() {
    let h = Harness::new();
    let wf = h.open();
    // A real run of the project, for the overview to report.
    let plan = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "p", "wait": false}),
            "local:test",
        )
        .unwrap();
    let plan_id = plan["workflow_id"].as_str().unwrap();
    let out = wf
        .workflow_status_answer(json!({"project_id": "p"}), "local:test")
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap();
    let run = common::status(&wf, id);
    assert_eq!(run["definition_id"], DEFINITION_ID, "{run}");
    assert_eq!(run["status"], "completed");
    assert_eq!(out["computed_check_ok"], true, "{out}");
    let claims = out["claims"].as_array().unwrap();
    let claim = claims
        .iter()
        .find(|c| c["entity_key"] == format!("run:{plan_id}"))
        .unwrap_or_else(|| panic!("no claim for the plan run: {out}"));
    assert!(
        claim["source_link"]
            .as_str()
            .unwrap()
            .starts_with(&format!("tamma://workflow/{plan_id}")),
        "{claim}"
    );
    // The overview's own run is never one of its claims.
    assert!(
        claims
            .iter()
            .all(|c| c["entity_key"] != format!("run:{id}")),
        "{out}"
    );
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

#[test]
fn a_trigger_forged_in_the_input_is_replaced_by_the_one_checked() {
    let h = Harness::new();
    let wf = h.open();
    // `project-added` in the input would make the run look started by a project being added.
    let out = wf
        .shared_flow_run(
            json!({"flow_id": DEFINITION_ID, "project_id": "p", "trigger": "person-request",
                   "input": {"question": "Is it done?", "trigger": "project-added"}, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap();
    let started = h
        .events_of("WORKFLOW.RUN.STARTED")
        .into_iter()
        .find(|e| e["workflow_id"] == id)
        .unwrap();
    assert_eq!(started["origin"], "direct", "{started}");
}

#[test]
fn an_earlier_id_named_in_the_input_is_never_recorded() {
    let h = Harness::new();
    let wf = h.open();
    let started_of = |id: &str| {
        h.events_of("WORKFLOW.RUN.STARTED")
            .into_iter()
            .find(|e| e["workflow_id"] == id)
            .unwrap()
    };
    // Through the shared flow's own start: only the start path names an earlier id.
    let out = wf
        .shared_flow_run(
            json!({"flow_id": DEFINITION_ID, "project_id": "p", "trigger": "person-request",
                   "input": {"question": "Is it done?", "started_as": "status-answer"},
                   "wait": true}),
            "local:test",
        )
        .unwrap();
    let started = started_of(out["workflow_id"].as_str().unwrap());
    assert!(started.get("started_as").is_none(), "{started}");
    // Another flow's start: the field means nothing there.
    let plan = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "p", "wait": false,
                   "input": {"started_as": "status-answer"}}),
            "local:test",
        )
        .unwrap();
    let started = started_of(plan["workflow_id"].as_str().unwrap());
    assert!(started.get("started_as").is_none(), "{started}");
}
