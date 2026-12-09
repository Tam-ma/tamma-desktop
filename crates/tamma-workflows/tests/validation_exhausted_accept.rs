//! "Approve and continue" on a step that ran out of repairs approves the draft it kept.
//!
//! The gridcalc-sort run (v0.1.50): the test specification was a well-formed document that
//! failed only the asked-items check, three times, and the step asked the person. They clicked
//! "Approve and continue" nine times; each click ran the step again from scratch, because the
//! draft was never stored and the approval only applied to a plan whose review rounds ran out.
//! A draft that is not a document at all can't be approved: its card offers no approval.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{pending_task, respond, Harness};
use serde_json::{json, Value};
use tamma_workflows::asked;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{ImplementPhase, PortError, Scripted};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::{WorkflowEvent, Workflows};

/// The gridcalc-sort request: two buttons whose labels are exact strings.
const BRIEF: &str = "# GridCalc: sort a column\n\n## Goals\n- Each column header has two buttons that read \"Sort A→Z\" and \"Sort Z→A\".\n- Sorting keeps every row together.\n\n## Acceptance criteria\n- Clicking \"Sort A→Z\" sorts the column ascending, and \"Sort Z→A\" sorts it descending.\n- There are node:test tests for both buttons.";

const FEEDBACK: &str = "Write the button labels exactly as the request gives them.";

/// The test specification as gridcalc-sort's step wrote it: negative assertions on the other
/// label, and (here) the ascending label changed from "Sort A→Z" to "Sort A->Z", an asked
/// exact string written differently, so the step fails its asked-items check every time.
fn gridcalc_spec(asc_label: &str) -> Value {
    json!({"cases": [
        {
            "id": "TC1",
            "taskId": "T1",
            "behavior": format!("AC-1: the ascending button reads \"{asc_label}\" and is not \"Sort Z→A\""),
            "given": "A column with the values 3, 1, 2",
            "when": format!("The person clicks \"{asc_label}\""),
            "expected": format!("The column reads 1, 2, 3; assert.strictEqual(sortAscText, \"{asc_label}\"); assert.notStrictEqual(sortAscText, \"Sort Z→A\")"),
        },
        {
            "id": "TC2",
            "taskId": "T2",
            "behavior": "AC-1: the descending button reads \"Sort Z→A\" and is not the ascending label",
            "expected": "The column reads 3, 2, 1; assert.strictEqual(sortDescText, \"Sort Z→A\")",
        },
    ]})
}

// ---------------------------------------------------------------------------------------
// A requirements model whose document lists every asked item under one criterion.

#[derive(Debug, Default)]
struct ReqModel;

impl RequirementsModel for ReqModel {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        let reply = match turn.stage.as_str() {
            "assess" => {
                json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.", "ambiguities": []})
            }
            _ => {
                let ids: Vec<String> = asked::build(&[asked::Source {
                    id: "brief".into(),
                    kind: asked::SourceKind::Message,
                    text: BRIEF.into(),
                }])
                .items
                .into_iter()
                .map(|i| i.id)
                .collect();
                json!({"issueId": "local", "criteria": [
                    {"id": "AC-1", "form": "checklist", "statement": "Both sort buttons sort the column as labelled.", "asks": ids},
                ], "summary": "Sort a column both ways.", "outOfScope": [], "assumptions": []})
            }
        };
        Ok(reply.to_string())
    }
}

struct Run {
    h: Harness,
    wf: Workflows,
    work: String,
}

/// Starts gridcalc-sort as an issue-to-PR run whose test specification is `specs`, in order,
/// and approves its requirements; returns once the run waits on the person.
fn start(specs: Vec<Value>) -> Run {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.requirements = Arc::new(ReqModel);
    cfg.requirements.gate_work = true;
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    for spec in specs {
        h.agent.push_body(K::TestSpec, spec);
    }
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "tests/sort.test.js",
            "test('ac1 sort buttons', () => { assert.ok(true); });\n",
        )],
    );
    h.runner
        .outcomes(&[false, true, true, true, true, true, true]);
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({"test_command": ["cargo", "test"], "confirmed_commands": [["cargo", "test"]]}))
    }));
    let dial = |value: u8| {
        wf.governance_dial_set(json!({"value": value}), "local:test")
            .unwrap();
    };
    dial(0);
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr", "project_id": "proj", "title": "Sort a column",
                "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                "input": {
                    "original_request": BRIEF,
                    "request_messages": [{"id": "brief", "text": BRIEF}],
                },
                "requirements": {"origin": "chat", "request_id": "brief"},
            }),
            "local:test",
        )
        .unwrap();
    let work = s["workflow_id"].as_str().unwrap().to_owned();
    let runs = wf.requirements_list(json!({"open_only": false})).unwrap();
    let req = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == work.as_str())
        .unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = wf.requirements_get(json!({"run_id": req})).unwrap();
    assert_eq!(r["stage"], "approve", "{r}");
    dial(100);
    wf.requirements_respond(
        json!({"run_id": req, "wait_id": r["wait"]["wait_id"], "choice": "approve"}),
        "local:test",
    )
    .unwrap();
    Run { h, wf, work }
}

impl Run {
    fn spec_turns(&self) -> usize {
        self.h
            .agent
            .calls()
            .iter()
            .filter(|c| c.document_type == K::TestSpec)
            .count()
    }

    fn task(&self) -> Value {
        let task = pending_task(&self.wf, &self.work);
        assert_eq!(task["reason"], "ValidationExhausted", "{task}");
        assert_eq!(task["title"], "Test plan needs your input", "{task}");
        task
    }

    /// The options the decision card shows, by id, from `LAWH.DECISION.PUBLISHED`.
    fn published_options(&self, task: &Value) -> Vec<String> {
        let published = self.h.events_of("LAWH.DECISION.PUBLISHED");
        let card = published
            .iter()
            .find(|p| p["decisionId"] == task["task_id"])
            .unwrap_or_else(|| panic!("{published:?}"));
        card["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap().to_owned())
            .collect()
    }

    fn documents(&self, event: &str, document_type: &str) -> Vec<Value> {
        self.h
            .events_of(event)
            .into_iter()
            .filter(|e| {
                e["document_type"] == document_type && e["workflow_id"] == self.work.as_str()
            })
            .collect()
    }
}

fn exhausted_spec() -> Run {
    let run = start(vec![gridcalc_spec("Sort A->Z"); 3]);
    assert_eq!(run.spec_turns(), 3, "the turn and its two repairs");
    let codes: Vec<String> = run
        .h
        .events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED")
        .iter()
        .filter(|e| e["document_type"] == "test-spec")
        .flat_map(|e| e["violation_codes"].as_array().unwrap().clone())
        .map(|c| c.as_str().unwrap().to_owned())
        .collect();
    assert!(
        codes.contains(&asked::EXACT_CHANGED.to_owned()),
        "{codes:?}"
    );
    run
}

/// gridcalc-sort: "Approve and continue" approves the kept test specification once, and the
/// run goes on to the implementation, instead of running the step again.
#[test]
fn approve_and_continue_accepts_the_kept_test_spec_and_moves_on() {
    let run = exhausted_spec();
    let task = run.task();
    assert_eq!(
        run.published_options(&task),
        ["accept", "request_revision", "reject"]
    );
    let evidence = &task["subject"]["evidence"];
    assert_eq!(evidence["can_accept"], true, "{task}");
    // #690: plain-language summary & open issues on escalation cards (no raw stage_id or
    // agent-repair directives in the main prompt; raw validator details stay in `violations`).
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("The test plan stage could not produce a test plan"),
        "expected plain-language summary, got: {summary}"
    );
    assert!(
        !summary.contains("test_spec") && !summary.contains("TestSpec"),
        "summary must not leak raw internal names: {summary}"
    );
    let plain_issues = evidence["plain_issues"]
        .as_array()
        .expect("evidence carries plain_issues");
    assert!(!plain_issues.is_empty(), "{evidence}");
    let first_issue = plain_issues[0].as_str().unwrap();
    assert!(
        first_issue.contains("Sort A→Z")
            && !first_issue.contains("character for character")
            && !first_issue.contains("Write it exactly as given")
            && !first_issue.contains("no normalising"),
        "plain_issues must translate raw agent-repair text: {first_issue}"
    );
    assert!(
        evidence["violations"][0]["code"] == asked::EXACT_CHANGED,
        "raw violations stay preserved for Details: {evidence}"
    );
    let kept = evidence["acceptable_document_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(task["subject"]["document_id"], kept.as_str());
    let escalated = run.documents("DOCUMENT.LIFECYCLE.ESCALATED", "test-spec");
    assert!(
        escalated.iter().any(|d| d["document_id"] == kept.as_str()),
        "{escalated:?}"
    );
    let doc = run.wf.document_get(json!({"document_id": kept})).unwrap();
    assert_eq!(doc["state"], "escalated", "{doc}");
    assert_eq!(doc["envelope"]["body"], gridcalc_spec("Sort A->Z"));

    respond(&run.wf, &task, "accept", json!({}));

    assert_eq!(run.spec_turns(), 3, "the step does not run again");
    let accepted = run.documents("DOCUMENT.ACCEPT.RECORDED", "test-spec");
    assert_eq!(accepted.len(), 1, "{accepted:?}");
    assert_eq!(accepted[0]["document_id"], kept.as_str());
    let doc = run.wf.document_get(json!({"document_id": kept})).unwrap();
    assert_eq!(doc["state"], "accepted", "{doc}");
    // The run moved on: the implementation ran with the approved specification.
    assert!(
        run.h
            .implementer
            .calls()
            .iter()
            .any(|c| c.phase == ImplementPhase::Red || c.phase == ImplementPhase::Green),
        "the implementation ran after the approved test specification"
    );
    let st = common::status(&run.wf, &run.work);
    assert_eq!(st["accepted"]["test_spec"], kept.as_str(), "{st}");
    assert!(
        pending_task(&run.wf, &run.work)["reason"] != "ValidationExhausted",
        "no new escalation for the step"
    );
}

/// "Request revision" on the same card runs the step again with the person's note, without
/// spending a review round.
#[test]
fn request_revision_runs_the_test_spec_again_with_the_note() {
    let mut specs = vec![gridcalc_spec("Sort A->Z"); 3];
    specs.push(tamma_workflows::documents::examples::valid_example(
        K::TestSpec,
    ));
    let run = start(specs);
    let task = run.task();
    let kept = task["subject"]["evidence"]["acceptable_document_id"]
        .as_str()
        .unwrap()
        .to_owned();
    respond(
        &run.wf,
        &task,
        "request_revision",
        json!({"feedback": FEEDBACK}),
    );
    let turns: Vec<_> = run
        .h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::TestSpec)
        .collect();
    assert_eq!(turns.len(), 4, "the step ran once more");
    let last = serde_json::to_string(&turns[3]).unwrap();
    assert!(
        last.contains(FEEDBACK),
        "the person's note reaches the step"
    );
    let doc = run.wf.document_get(json!({"document_id": kept})).unwrap();
    assert_eq!(
        doc["state"], "escalated",
        "the kept draft was not approved: {doc}"
    );
    let accepted = run.documents("DOCUMENT.ACCEPT.RECORDED", "test-spec");
    assert!(
        accepted.iter().all(|d| d["document_id"] != kept.as_str()),
        "{accepted:?}"
    );
}

/// Only a person approves a draft that failed its checks: Tamma or an agent answering the card
/// with "accept" does not.
#[test]
fn only_a_person_approves_the_kept_draft() {
    for principal in ["orc:proj:orc-1", "agent:proj:dev-1"] {
        let run = exhausted_spec();
        let task = run.task();
        let kept = task["subject"]["evidence"]["acceptable_document_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let _ = run.wf.task_respond(
            json!({
                "task_id": task["task_id"], "expected_revision": task["revision"],
                "command_id": format!("cmd-{principal}"), "response": "accept",
            }),
            principal,
        );
        let doc = run.wf.document_get(json!({"document_id": kept})).unwrap();
        assert_ne!(doc["state"], "accepted", "{principal}: {doc}");
        let accepted = run.documents("DOCUMENT.ACCEPT.RECORDED", "test-spec");
        assert!(
            accepted.iter().all(|d| d["document_id"] != kept.as_str()),
            "{principal}: {accepted:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// A draft that is not a document.

fn start_plan(wf: &Workflows) -> String {
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "issue_id": "ISSUE-1", "project_id": "proj", "brief": "Add rate limiting."}),
            "local:test",
        )
        .unwrap();
    s["workflow_id"].as_str().unwrap().to_owned()
}

fn options_of(h: &Harness, task: &Value) -> Vec<String> {
    h.events_of("LAWH.DECISION.PUBLISHED")
        .iter()
        .find(|p| p["decisionId"] == task["task_id"])
        .unwrap()["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Three replies that are not a test specification: nothing is stored, and the card offers
/// only "Request revision" and "Reject".
#[test]
fn a_malformed_draft_is_not_kept_and_cannot_be_approved() {
    let run = start(vec![json!({"bogus": true}); 3]);
    let task = run.task();
    assert_eq!(task["subject"]["evidence"]["can_accept"], false, "{task}");
    assert!(task["subject"]["evidence"]["acceptable_document_id"].is_null());
    assert!(task["subject"]["document_id"].is_null(), "{task}");
    assert!(run
        .documents("DOCUMENT.PRODUCE.RECORDED", "test-spec")
        .is_empty());
    assert_eq!(run.published_options(&task), ["request_revision", "reject"]);
    let inbox = run.wf.task_inbox(json!({"workflow_id": run.work})).unwrap();
    assert!(
        inbox["tasks"][0]["summary"]
            .as_str()
            .unwrap()
            .ends_with("Request a revision or reject."),
        "{inbox}"
    );
}

/// A plan whose first round was reviewed, then whose revision is three malformed replies: an
/// "accept" on the card (an older desktop could still send one) runs the step again and never
/// approves the first round's plan.
#[test]
fn an_earlier_rounds_document_is_never_approved_for_a_malformed_revision() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "request_changes".into(),
            issues: vec![json!({"id": "i-1", "severity": "major", "category": "correctness", "description": "Missing rollback task.", "proposedAction": "Add a rollback task."})],
        },
    );
    h.agent.push_body(
        K::Plan,
        tamma_workflows::documents::examples::valid_example(K::Plan),
    );
    for _ in 0..3 {
        h.agent.push_body(K::Plan, json!({"bogus": true}));
    }
    let id = start_plan(&wf);
    let task = pending_task(&wf, &id);
    assert_eq!(task["reason"], "ValidationExhausted", "{task}");
    assert_eq!(task["subject"]["evidence"]["can_accept"], false, "{task}");
    assert_eq!(options_of(&h, &task), ["request_revision", "reject"]);
    let first = task["subject"]["document_id"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "the first round's plan is still the run's document: {:?}",
                h.events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED")
            )
        })
        .to_owned();
    let plans_before = h
        .agent
        .calls()
        .iter()
        .filter(|c| c.document_type == K::Plan)
        .count();
    assert_eq!(plans_before, 4);

    respond(&wf, &task, "accept", json!({}));

    let accepted: Vec<Value> = h
        .events_of("DOCUMENT.ACCEPT.RECORDED")
        .into_iter()
        .filter(|d| d["document_id"] == first.as_str())
        .collect();
    assert!(
        accepted.is_empty(),
        "the stale plan was approved: {accepted:?}"
    );
    let plans_after = h
        .agent
        .calls()
        .iter()
        .filter(|c| c.document_type == K::Plan)
        .count();
    assert!(plans_after > plans_before, "the step ran again");
}
