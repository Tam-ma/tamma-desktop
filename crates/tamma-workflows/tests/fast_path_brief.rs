//! Small-task fast path (`WorkBrief` / `brief` stage) validation tests.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use common::{design_brief, git, pending_task, respond, Harness};
use serde_json::{json, Value};
use tamma_workflows::asked::{self, Source, SourceKind};
use tamma_workflows::documents::{examples, DocumentTypeKey as K};
use tamma_workflows::fast_path::stage as brief_stage;
use tamma_workflows::ports::{ChatReply, ImplementPhase, PortError, ToolCall};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::{WorkflowEvent, Workflows};

const EXACT_FORMAT: &str = "€50.00 → $54.25";
const ASK_BRIEF: &str = "# Currency formatting\n\n## Goals\n- Format every expense row as \"€50.00 → $54.25\" with the arrow.\n- Support exporting rows to CSV.\n";

#[derive(Debug, Default)]
struct ReqModel {
    replies: Mutex<HashMap<String, VecDeque<Value>>>,
}

impl ReqModel {
    fn push(&self, stage: &str, reply: Value) {
        self.replies
            .lock()
            .unwrap()
            .entry(stage.into())
            .or_default()
            .push_back(reply);
    }
}

impl RequirementsModel for ReqModel {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        let reply = self
            .replies
            .lock()
            .unwrap()
            .get_mut(&turn.stage)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| match turn.stage.as_str() {
                "assess" => json!({
                    "score": 0.1,
                    "confidence": 0.9,
                    "rationale": "Clear.",
                    "ambiguities": []
                }),
                _ => json!({
                    "issueId": "local",
                    "criteria": [],
                    "summary": "Summary.",
                    "outOfScope": [],
                    "assumptions": []
                }),
            });
        Ok(reply.to_string())
    }
}

/// Replaces the workflow's graph with a single `brief` stage so validation in `step_produce`
/// can be exercised directly.
fn install_brief_stage(h: &Harness, workflow_id: &str) {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let graph = vec![brief_stage()];
    db.execute(
        "UPDATE workflows SET graph = ?2 WHERE workflow_id = ?1",
        rusqlite::params![workflow_id, serde_json::to_string(&graph).unwrap()],
    )
    .unwrap();
}

/// Starts a workflow with a single `brief` stage and no requirements gate.
fn start_brief_only(h: &Harness, wf: &Workflows, repo: Option<&std::path::Path>) -> String {
    wf.set_kicker(Arc::new(|_| {}));
    let mut params = json!({
        "definition_id": "adl.plan",
        "issue_id": "ISSUE-1",
        "project_id": "proj",
        "brief": "Add greeting helper.",
        "wait": false,
    });
    if let Some(repo) = repo {
        params["repo_path"] = json!(repo.to_string_lossy());
    }
    let run = wf.workflow_start(params, "local:test").unwrap();
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    install_brief_stage(h, &id);
    id
}

/// Opens a workflow runtime with the real requirements gate enabled so approved requirements
/// and the `asked` ledger are populated through production code.
fn open_with_requirements(h: &Harness) -> (Workflows, Arc<ReqModel>) {
    let model = Arc::new(ReqModel::default());
    let mut cfg = h.config();
    cfg.requirements.gate_work = true;
    cfg.ports.requirements = model.clone();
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
    (wf, model)
}

/// Starts a workflow gated by requirements, replaces its graph with `[brief]`, and approves
/// the requirements so `brief` runs with real approved requirements and asked ledger.
fn start_brief_with_requirements(
    h: &Harness,
    wf: &Workflows,
    model: &ReqModel,
    message_text: &str,
    criteria: Value,
) -> String {
    model.push(
        "write",
        json!({
            "issueId": "local",
            "criteria": criteria,
            "summary": "Deliver the requested behavior.",
            "outOfScope": [],
            "assumptions": []
        }),
    );
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Small task",
                "input": {
                    "original_request": message_text,
                    "request_messages": [{"id": "msg-1", "text": message_text}],
                },
                "requirements": {"origin": "chat", "request_id": "msg-1"},
            }),
            "local:test",
        )
        .unwrap();
    let work_id = started["workflow_id"].as_str().unwrap().to_owned();
    install_brief_stage(h, &work_id);

    let runs = wf.requirements_list(json!({"open_only": false})).unwrap();
    let req_run_id = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == work_id.as_str())
        .unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let req = wf.requirements_get(json!({"run_id": req_run_id})).unwrap();
    assert_eq!(req["stage"], "approve", "{req}");
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.requirements_respond(
        json!({
            "run_id": req_run_id,
            "wait_id": req["wait"]["wait_id"],
            "choice": "approve",
        }),
        "local:test",
    )
    .unwrap();
    work_id
}

fn work_brief_calls(h: &Harness) -> Vec<tamma_workflows::ports::AgentRequest> {
    h.agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::WorkBrief)
        .collect()
}

/// Case 1: an acceptance criterion with no planned test is sent back with
/// `PLAN.ACCEPTANCE_TEST_MISSING` prefixed under `/plan`.
#[test]
fn brief_rejects_acceptance_criterion_with_no_test() {
    let h = Harness::new();
    let (wf, model) = open_with_requirements(&h);
    let ledger = asked::build(&[Source {
        id: "msg-1".into(),
        kind: SourceKind::Message,
        text: "Add a greet helper.".into(),
    }]);
    let asks: Vec<String> = ledger.items.iter().map(|i| i.id.clone()).collect();

    // First draft: no acceptanceTests at all (AC-1 and AC-2 missing).
    let bad = examples::valid_example(K::WorkBrief);
    // Repair draft: covers both criteria.
    let mut good = examples::valid_example(K::WorkBrief);
    good["plan"]["acceptanceTests"] = json!([
        {"criterion": "AC-1", "test": "ac1_greets_by_name"},
        {"criterion": "AC-2", "test": "ac2_handles_empty_name"}
    ]);
    h.agent.push_body(K::WorkBrief, bad);
    h.agent.push_body(K::WorkBrief, good);

    let _work_id = start_brief_with_requirements(
        &h,
        &wf,
        &model,
        "Add a greet helper.",
        json!([
            {"id": "AC-1", "form": "checklist", "statement": "Greets by name.", "asks": asks},
            {"id": "AC-2", "form": "checklist", "statement": "Handles empty name.", "asks": []}
        ]),
    );

    let calls = work_brief_calls(&h);
    assert_eq!(calls.len(), 2, "invalid draft triggers repair");
    let repair_violations = &calls[1].violations;
    assert!(
        repair_violations
            .iter()
            .any(|v| v.code == "PLAN.ACCEPTANCE_TEST_MISSING" && v.pointer.starts_with("/plan")),
        "expected PLAN.ACCEPTANCE_TEST_MISSING under /plan, got {repair_violations:?}"
    );
}

/// The prompt calls for separate fields so an ordering instruction cannot apply
/// to the comparison of the literal.
#[test]
fn brief_puts_sorting_in_behavior_and_accepts_the_exact_formula_in_one_call() {
    check_gridcalc_brief(None);
}

#[test]
fn brief_repairs_a_gridcalc_order_with_an_extra_sentence_without_case_words() {
    // Without "case-only ties" or a trailing clause, the extra sentence alone
    // disqualifies this otherwise strict ordering and formula assertion.
    check_gridcalc_brief(Some(
        "Ascending orders numbers (9 before 10), case-insensitive text, FALSE, TRUE. Descending reverses those groups and their values. Assert the moved row-3 formula at row 2 equals `=B2*C2` byte for byte."
    ));
}

#[test]
fn brief_repairs_the_recorded_mixed_gridcalc_expectation_once() {
    // GRID-112, run 20261213T015802, PROVIDER_RUN.TURN.STREAMED event 676, T3.expected.
    check_gridcalc_brief(Some(
        "Pin the first row exactly when every nonblank value there is text and a number occurs anywhere below in the selection. Ascending orders numbers (9 before 10), case-insensitive text, FALSE, TRUE. Descending reverses those groups and their values. Errors then blanks trail both, and ties retain input order, including case-only ties. Assert the moved row-3 formula at row 2 equals `=B2*C2` byte for byte, outside raw cells match the original, the direct reference reads the new occupant, and the total keeps its range and sum."
    ));
}

fn check_gridcalc_brief(mixed: Option<&str>) {
    let h = Harness::new();
    let (wf, model) = open_with_requirements(&h);
    let mut brief = examples::valid_example(K::WorkBrief);
    brief["plan"]["acceptanceTests"] = json!([
        {"criterion": "AC-1", "test": "ac1_moved_formula"}
    ]);
    if let Some(expected) = mixed {
        let mut recorded = brief.clone();
        recorded["testSpec"]["cases"][0]["behavior"] = json!(
            "Exercise both directions on tagged sparse rows with calculated keys, a non-leftmost active column, an external direct reference and a total below."
        );
        recorded["testSpec"]["cases"][0]["expected"] = json!(expected);
        h.agent.push_body(K::WorkBrief, recorded);
    }
    brief["testSpec"]["cases"][0]["behavior"] = json!(
        "Ascending orders numbers (9 before 10), case-insensitive text, FALSE, TRUE. Descending reverses those groups and their values. Errors then blanks trail both, and ties retain input order, including case-only ties."
    );
    brief["testSpec"]["cases"][0]["expected"] =
        json!("Assert the moved row-3 formula at row 2 equals `=B2*C2` byte for byte.");
    h.agent.push_body(K::WorkBrief, brief.clone());
    let id = start_brief_with_requirements(
        &h,
        &wf,
        &model,
        "Keep the formula `=B2*C2` working after sorting.",
        json!([{
            "id": "AC-1",
            "form": "checklist",
            "statement": "The moved formula reads exactly `=B2*C2`.",
            "asks": ["ASK-1"]
        }]),
    );

    let calls = work_brief_calls(&h);
    let repairs = h.events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED");
    assert_eq!(repairs.len(), usize::from(mixed.is_some()), "{repairs:?}");
    assert_eq!(calls.len(), 1 + repairs.len());
    if mixed.is_some() {
        assert!(calls[1]
            .violations
            .iter()
            .any(|v| v.code == asked::EXACT_CHANGED));
    }
    let prompt = calls[0].render_prompt();
    assert!(prompt.contains("<tamma-exact-strings untrusted=\"true\">\n- ASK-1: \"=B2*C2\""));
    assert!(prompt.contains("Copy exact strings from the `tamma-exact-strings` list"));
    assert!(prompt.contains("put the literal in `expected` and describe unrelated rules such as case-insensitive sorting in `behavior`"));
    let status = common::status(&wf, &id);
    let spec = wf
        .document_get(json!({"document_id": status["accepted"]["test_spec"]}))
        .unwrap();
    assert_eq!(spec["envelope"]["body"], brief["testSpec"]);
}

/// Case 2: a changed exact string in `testSpec` is sent back with `ASKED.EXACT_STRING_CHANGED`
/// prefixed under `/testSpec`.
#[test]
fn brief_rejects_changed_exact_string() {
    let h = Harness::new();
    let (wf, model) = open_with_requirements(&h);
    let ledger = asked::build(&[Source {
        id: "msg-1".into(),
        kind: SourceKind::Message,
        text: ASK_BRIEF.into(),
    }]);
    let asks: Vec<String> = ledger.items.iter().map(|i| i.id.clone()).collect();

    // First draft: changes the arrow `→` to ASCII `->` in testSpec.
    let mut bad = examples::valid_example(K::WorkBrief);
    bad["plan"]["acceptanceTests"] = json!([
        {"criterion": "AC-1", "test": "ac1_formats_row_exact"}
    ]);
    bad["testSpec"]["cases"][0]["expected"] =
        json!("Row displays \"€50.00 -> $54.25\" with ASCII arrow.");

    // Repair draft: writes the exact string byte-for-byte.
    let mut good = bad.clone();
    good["testSpec"]["cases"][0]["expected"] =
        json!(format!("Row displays \"{EXACT_FORMAT}\" verbatim."));

    h.agent.push_body(K::WorkBrief, bad);
    h.agent.push_body(K::WorkBrief, good);

    let _work_id = start_brief_with_requirements(
        &h,
        &wf,
        &model,
        ASK_BRIEF,
        json!([
            {"id": "AC-1", "form": "checklist", "statement": format!("Formats row as \"{EXACT_FORMAT}\" and exports CSV."), "asks": asks}
        ]),
    );

    let calls = work_brief_calls(&h);
    assert_eq!(calls.len(), 2, "changed exact string triggers repair");
    let repair_violations = &calls[1].violations;
    assert!(
        repair_violations
            .iter()
            .any(|v| v.code == asked::EXACT_CHANGED && v.pointer.starts_with("/testSpec")),
        "expected ASKED.EXACT_STRING_CHANGED under /testSpec, got {repair_violations:?}"
    );
}

/// Case 3: an asked item left uncovered in `plan` is sent back with `ASKED.MISSING`
/// prefixed under `/plan`.
#[test]
fn brief_rejects_uncovered_asked_item() {
    let h = Harness::new();
    let (wf, model) = open_with_requirements(&h);
    let ledger = asked::build(&[Source {
        id: "msg-1".into(),
        kind: SourceKind::Message,
        text: ASK_BRIEF.into(),
    }]);
    assert!(
        ledger.items.len() >= 2,
        "expected at least 2 asked items, got {:?}",
        ledger.items
    );
    let first_ask = ledger.items[0].id.clone();
    let second_ask = ledger.items[1].id.clone();

    // First draft: plan covers AC-1 (first_ask) only; second_ask is uncovered.
    // (AC-1 delivers first_ask; AC-2 delivers second_ask; we omit second_ask by having
    //  only one criterion for first_ask while both items are live in the ledger.)
    let mut bad = examples::valid_example(K::WorkBrief);
    bad["plan"]["acceptanceTests"] = json!([
        {"criterion": "AC-1", "test": "ac1_formats_row"}
    ]);

    // Repair draft: cites second_ask explicitly in plan summary.
    let mut good = bad.clone();
    good["plan"]["summary"] = json!(format!("Deliver {first_ask} and {second_ask}."));

    h.agent.push_body(K::WorkBrief, bad);
    h.agent.push_body(K::WorkBrief, good);

    // Note: requirements approves AC-1 with first_ask only, while the ledger still holds
    // second_ask (simulate a requirements document whose criterion only listed first_ask).
    // Wait: requirements_problems checks uncovered during requirements write, so attach
    // second_ask to AC-2 and have the plan omit AC-2 OR check directly with AC-1 covering
    // first_ask and plan citing AC-1 but not second_ask when requirements has both criteria:
    // Actually, if AC-1 has [asks ASK-1] and AC-2 has [asks ASK-2] and the plan names AC-1
    // in acceptanceTests (missing AC-2), BOTH PLAN.ACCEPTANCE_TEST_MISSING AND ASKED.MISSING
    // fire together in one repair turn!
    let _work_id = start_brief_with_requirements(
        &h,
        &wf,
        &model,
        ASK_BRIEF,
        json!([
            {"id": "AC-1", "form": "checklist", "statement": "Formats row.", "asks": [first_ask]},
            {"id": "AC-2", "form": "checklist", "statement": "Exports rows to CSV.", "asks": [second_ask]}
        ]),
    );

    let calls = work_brief_calls(&h);
    assert!(calls.len() >= 2, "uncovered asked item triggers repair");
    let repair_violations = &calls[1].violations;
    assert!(
        repair_violations
            .iter()
            .any(|v| v.code == asked::MISSING && v.pointer.starts_with("/plan")),
        "expected ASKED.MISSING under /plan, got {repair_violations:?}"
    );
}

/// A draft with a brief violation (here an unknown test task) and an uncovered asked item
/// gets both in its one repair turn: the asked-item check does not wait for the other
/// violations to be fixed first. Tabby i17t: two repair rounds, 4 minutes.
#[test]
fn brief_repair_names_asked_items_with_the_other_violations() {
    let h = Harness::new();
    let (wf, model) = open_with_requirements(&h);
    let ledger = asked::build(&[Source {
        id: "msg-1".into(),
        kind: SourceKind::Message,
        text: ASK_BRIEF.into(),
    }]);
    let first_ask = ledger.items[0].id.clone();
    let second_ask = ledger.items[1].id.clone();

    let mut bad = examples::valid_example(K::WorkBrief);
    bad["plan"]["acceptanceTests"] = json!([
        {"criterion": "AC-1", "test": "ac1_formats_row"}
    ]);
    bad["testSpec"]["cases"][0]["taskId"] = json!("NO-SUCH-TASK");
    let mut good = examples::valid_example(K::WorkBrief);
    good["plan"]["acceptanceTests"] = bad["plan"]["acceptanceTests"].clone();
    good["plan"]["summary"] = json!(format!("Deliver {first_ask} and {second_ask}."));
    h.agent.push_body(K::WorkBrief, bad);
    h.agent.push_body(K::WorkBrief, good);

    let _work_id = start_brief_with_requirements(
        &h,
        &wf,
        &model,
        ASK_BRIEF,
        json!([
            {"id": "AC-1", "form": "checklist", "statement": "Formats row.", "asks": [first_ask]},
            {"id": "AC-2", "form": "checklist", "statement": "Exports rows to CSV.", "asks": [second_ask]}
        ]),
    );

    let calls = work_brief_calls(&h);
    assert!(calls.len() >= 2, "the draft triggers a repair");
    let codes: Vec<&str> = calls[1]
        .violations
        .iter()
        .map(|v| v.code.as_str())
        .collect();
    assert!(
        codes.contains(&"TEST_SPEC.UNKNOWN_TASK"),
        "expected TEST_SPEC.UNKNOWN_TASK, got {codes:?}"
    );
    assert!(
        calls[1]
            .violations
            .iter()
            .any(|v| v.code == asked::MISSING && v.pointer.starts_with("/plan")),
        "expected ASKED.ITEM_MISSING under /plan in the same repair, got {codes:?}"
    );
}

/// Case 4: a test case with an unknown `taskId` is sent back with `TEST_SPEC.UNKNOWN_TASK`
/// prefixed under `/testSpec`.
#[test]
fn brief_rejects_test_case_with_unknown_task_id() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let mut bad = examples::valid_example(K::WorkBrief);
    bad["testSpec"]["cases"][0]["taskId"] = json!("NO-SUCH-TASK");
    let good = examples::valid_example(K::WorkBrief);
    h.agent.push_body(K::WorkBrief, bad);
    h.agent.push_body(K::WorkBrief, good);

    let id = start_brief_only(&h, &wf, None);
    wf.drive(&id).unwrap();

    let calls = work_brief_calls(&h);
    assert_eq!(calls.len(), 2, "unknown taskId triggers repair");
    let repair_violations = &calls[1].violations;
    assert!(
        repair_violations.iter().any(|v| {
            v.code == "TEST_SPEC.UNKNOWN_TASK" && v.pointer == "/testSpec/cases/0/taskId"
        }),
        "expected TEST_SPEC.UNKNOWN_TASK at /testSpec/cases/0/taskId, got {repair_violations:?}"
    );
}

/// Case 5: when `plan` touches frontend files and `ux` is omitted, validation reports
/// `WORK_BRIEF.UX_MISSING` at `/ux`.
#[test]
fn brief_requires_ux_when_plan_touches_frontend_files() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let mut bad = examples::valid_example(K::WorkBrief);
    bad["plan"]["tasks"][0]["files"] = json!(["src/SettingsView.svelte"]);
    assert!(bad.get("ux").is_none());

    // Repair draft switches back to backend-only files (or includes a grounded ux brief).
    let good = examples::valid_example(K::WorkBrief);
    h.agent.push_body(K::WorkBrief, bad);
    h.agent.push_body(K::WorkBrief, good);

    let id = start_brief_only(&h, &wf, Some(&repo));
    wf.drive(&id).unwrap();

    let calls = work_brief_calls(&h);
    assert_eq!(calls.len(), 2, "missing ux triggers repair");
    let repair_violations = &calls[1].violations;
    assert!(
        repair_violations
            .iter()
            .any(|v| v.code == "WORK_BRIEF.UX_MISSING" && v.pointer == "/ux"),
        "expected WORK_BRIEF.UX_MISSING at /ux, got {repair_violations:?}"
    );
}

/// The brief writes the design too, so it gets what the design stage gets: the design rules
/// and the project's design files. A project with no design files gets neither.
#[test]
fn brief_gets_the_design_rules_and_evidence_only_when_the_project_has_design_files() {
    for with_css in [true, false] {
        let (h, repo) = Harness::new().with_git();
        if with_css {
            std::fs::write(repo.join("styles.css"), ".card { color: #123456; }\n").unwrap();
            git(&repo, &["add", "styles.css"]);
            git(&repo, &["commit", "-qm", "styles"]);
        }
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.agent
            .push_body(K::WorkBrief, examples::valid_example(K::WorkBrief));
        let id = start_brief_only(&h, &wf, Some(&repo));
        wf.drive(&id).unwrap();
        let calls = work_brief_calls(&h);
        let brief = &calls[0].brief;
        assert_eq!(
            brief.contains("<tamma-project-evidence"),
            with_css,
            "with_css={with_css}: {brief}"
        );
        assert_eq!(
            brief.contains("write it to these rules"),
            with_css,
            "with_css={with_css}"
        );
        if with_css {
            assert!(brief.contains("styles.css"), "{brief}");
        }
    }
}

/// Case 6: an ambiguity with `recommendation: "clarify"` inside `WorkBrief` opens a
/// clarification card for the person.
#[test]
fn brief_ambiguity_clarify_opens_clarification_card() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let mut body = examples::valid_example(K::WorkBrief);
    body["ambiguity"] = json!({
        "score": 0.75,
        "threshold": 0.5,
        "recommendation": "clarify",
        "ambiguities": [{
            "id": "amb-q1",
            "kind": "requirement",
            "description": "Should empty input return an error or default text?",
            "impact": "high"
        }]
    });
    h.agent.push_body(K::WorkBrief, body);

    let id = start_brief_only(&h, &wf, None);
    wf.drive(&id).unwrap();

    let st = common::status(&wf, &id);
    assert_eq!(st["status"], "waiting", "{st}");
    let task = pending_task(&wf, &id);
    assert_eq!(task["kind"], "clarification", "{task}");
    assert_eq!(
        task["subject"]["questions"][0]["question"],
        "Should empty input return an error or default text?"
    );
}

/// Replaces the four planning stages of `adl.issue-to-pr` with `brief` in SQLite.
fn install_brief_issue_to_pr_graph(h: &Harness, workflow_id: &str) {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut graph = tamma_workflows::engine::definition("adl.issue-to-pr")
        .unwrap()
        .stages;
    graph.retain(|s| {
        !matches!(
            s.id(),
            "research" | "ambiguity" | "plan" | "test_spec" | "ux_design"
        )
    });
    graph.insert(0, brief_stage());
    db.execute(
        "UPDATE workflows SET graph = ?2 WHERE workflow_id = ?1",
        rusqlite::params![workflow_id, serde_json::to_string(&graph).unwrap()],
    )
    .unwrap();
}

/// Commit 3: accepting `brief` splits it into separate accepted documents (`research`,
/// `ambiguity`, `plan`, `test_spec`) and sets the `ux_design` skip record when there is no UI,
/// so `implement` runs unchanged and passes `InputSet::enforce`.
#[test]
fn brief_splits_into_separate_documents_and_implement_passes_input_enforce() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.set_kicker(Arc::new(|_| {}));

    let body = examples::valid_example(K::WorkBrief);
    h.agent.push_body(K::WorkBrief, body.clone());
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/greeting.rs", "#[test] fn greets() {}\n")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/greeting.rs", "pub fn greet() {}\n")],
    );
    h.runner.outcomes(&[false, true, true]);

    let run = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-SPLIT-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "brief": "Add a greeting helper.",
                "title": "Add greeting",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    install_brief_issue_to_pr_graph(&h, &id);
    wf.drive(&id).unwrap();

    let st = common::status(&wf, &id);
    common::assert_ended(&st);

    // Every split part is recorded as its own accepted document with matching type and body.
    for (stage_key, expected_wire, field) in [
        ("research", "findings", "findings"),
        ("ambiguity", "ambiguity-assessment", "ambiguity"),
        ("plan", "plan", "plan"),
        ("test_spec", "test-spec", "testSpec"),
    ] {
        let doc_id = st["accepted"][stage_key]
            .as_str()
            .unwrap_or_else(|| panic!("missing accepted[{stage_key}]: {st}"));
        let doc = wf.document_get(json!({"document_id": doc_id})).unwrap();
        assert_eq!(doc["state"], "accepted", "{stage_key}: {doc}");
        assert_eq!(
            doc["envelope"]["documentType"], expected_wire,
            "{stage_key}"
        );
        assert_eq!(doc["envelope"]["body"], body[field], "{stage_key}");
    }
    assert!(st["accepted"].get("ux_design").is_none());
    assert_eq!(st["outputs"]["ux_design"]["not_applicable"], true);
    assert!(
        st["outputs"]["ux_design"]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("touches no interface files")),
        "expected neutral non-UI skip reason: {}",
        st["outputs"]["ux_design"]
    );
    // Non-UI repos do not receive UI design evidence in the brief prompt.
    let brief_call = work_brief_calls(&h).into_iter().next().unwrap();
    assert!(
        !brief_call.brief.contains("tamma-project-evidence"),
        "non-UI brief should not carry design evidence"
    );

    // Implement ran cleanly and passed InputSet::enforce with the split plan and test spec.
    let impl_calls = h.implementer.calls();
    assert!(
        !impl_calls.is_empty(),
        "implement stage must run after split"
    );
    for call in &impl_calls {
        assert_eq!(call.plan, body["plan"]);
        assert_eq!(call.test_spec.as_ref(), Some(&body["testSpec"]));
        assert!(call.design_brief.is_none());
    }
    let recorded = h.events_of("WORKFLOW.INPUTS.RECORDED");
    for stage_key in ["implement:red", "implement:green"] {
        let turn = recorded
            .iter()
            .find(|e| e["stage_key"] == stage_key)
            .unwrap_or_else(|| panic!("no {stage_key} input record: {recorded:?}"));
        let kinds: Vec<&str> = turn["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|i| i["kind"].as_str())
            .collect();
        assert!(kinds.contains(&"plan"), "{stage_key} missing plan: {turn}");
        assert!(
            kinds.contains(&"test_spec"),
            "{stage_key} missing test_spec: {turn}"
        );
    }
}

/// Commit 3 (UI variant): when `WorkBrief.ux` is present, splitting records
/// `accepted["ux_design"]`, sets `outputs["ux_design"]` to `ux_design::artifact(..)`, and
/// passes the design brief to `implement` with `InputSet::enforce` passing.
#[test]
fn brief_with_ux_splits_ux_design_artifact_and_feeds_implement() {
    let (h, repo) = Harness::new().with_git();
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("index.html"),
        "<!doctype html><html lang=\"en\"><body><main><h1>Fixture</h1><button type=\"button\">Save</button></main></body></html>\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/theme.css"),
        ":root { --fixture-accent: #315b7d; }\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/FixtureButton.svelte"),
        "<button class=\"fixture-button\"><slot /></button>\n",
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "ui fixture"]);

    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.set_kicker(Arc::new(|_| {}));

    let ux = design_brief();
    let mut body = examples::valid_example(K::WorkBrief);
    body["plan"]["tasks"][0]["files"] = json!(["src/FixtureButton.svelte"]);
    body["ux"] = ux.clone();
    h.agent.push_body(K::WorkBrief, body.clone());
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/ui.rs", "#[test] fn renders() {}\n")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/FixtureButton.svelte", "<button>Save</button>\n")],
    );
    h.runner.outcomes(&[false, true, true]);

    let run = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-SPLIT-UX",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "brief": "Update settings screen button.",
                "title": "Update settings button",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    install_brief_issue_to_pr_graph(&h, &id);
    wf.drive(&id).unwrap();

    let st = common::status(&wf, &id);
    common::assert_ended(&st);

    let ux_doc_id = st["accepted"]["ux_design"]
        .as_str()
        .unwrap_or_else(|| panic!("missing accepted[ux_design]: {st}"));
    let ux_doc = wf.document_get(json!({"document_id": ux_doc_id})).unwrap();
    assert_eq!(ux_doc["state"], "accepted");
    assert_eq!(ux_doc["envelope"]["documentType"], "ux-spec");
    assert_eq!(ux_doc["envelope"]["body"], ux);
    assert_eq!(st["outputs"]["ux_design"]["artifact_id"], ux_doc_id);
    assert_eq!(st["outputs"]["ux_design"]["brief"], ux);
    assert_eq!(
        st["outputs"]["ux_design"]["checkable_items"],
        ux["checkableItems"]
    );
    // UI repos receive grounded project design evidence on the `brief` turn.
    let brief_call = work_brief_calls(&h).into_iter().next().unwrap();
    assert!(
        brief_call.brief.contains("tamma-project-evidence"),
        "UI brief must receive project design evidence:\n{}",
        brief_call.brief
    );

    let impl_calls = h.implementer.calls();
    assert!(!impl_calls.is_empty());
    for call in &impl_calls {
        assert_eq!(call.design_brief.as_ref(), Some(&ux));
    }
    let recorded = h.events_of("WORKFLOW.INPUTS.RECORDED");
    let red = recorded
        .iter()
        .find(|e| e["stage_key"] == "implement:red")
        .unwrap();
    let kinds: Vec<&str> = red["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["kind"].as_str())
        .collect();
    assert!(
        kinds.contains(&"design"),
        "implement:red missing design: {red}"
    );
}

fn open_with_fast_path(h: &Harness) -> Workflows {
    let mut cfg = h.config();
    cfg.fast_path = true;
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
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf
}

fn stage_ids(status: &Value) -> Vec<String> {
    status["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stage_id"].as_str().unwrap().to_owned())
        .collect()
}

fn workflow_params(h: &Harness, workflow_id: &str) -> Value {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let raw: String = db
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id = ?1",
            [workflow_id],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// Commit 4 (a): a small run replaces `research`, `ambiguity`, `plan`, and `test_spec` with
/// one `brief` stage and sets `params.fast_path = true`.
#[test]
fn small_run_has_brief_stage_and_records_fast_path_param() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_fast_path(&h);

    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-FP-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "brief": "Add a greeting helper.",
                "title": "Add greeting",
                "dry_run": true,
            }),
            "local:test",
        )
        .unwrap();
    let ids = stage_ids(&s);
    assert_eq!(ids[0], "brief", "stages: {ids:?}");
    for old in ["research", "ambiguity", "plan", "test_spec"] {
        assert!(
            !ids.contains(&old.to_owned()),
            "unexpected {old} in {ids:?}"
        );
    }
    assert!(ids.contains(&"implement".to_owned()), "{ids:?}");

    let id = s["workflow_id"].as_str().unwrap();
    let params = workflow_params(&h, id);
    assert_eq!(params["fast_path"], json!(true), "{params}");
}

/// Commit 4 (b): a large run (long brief, > 300 tracked files, or migration/security/multi-service
/// work) keeps the full 4-stage planning list, while `input.size = "large"` falls through to the
/// heuristic so a small repo + short brief still gets the `brief` stage.
#[test]
fn large_run_keeps_full_stage_list() {
    // 1. Brief over the length limit.
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_fast_path(&h);
    let long_brief = "a".repeat(tamma_workflows::fast_path::MAX_BRIEF_CHARS + 1);
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-LRG-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": long_brief,
                "dry_run": true,
            }),
            "local:test",
        )
        .unwrap();
    let ids = stage_ids(&s);
    assert!(
        !ids.contains(&"brief".to_owned()),
        "long brief got fast path: {ids:?}"
    );
    for full in ["research", "ambiguity", "plan", "test_spec"] {
        assert!(ids.contains(&full.to_owned()), "missing {full} in {ids:?}");
    }
    assert!(workflow_params(&h, s["workflow_id"].as_str().unwrap())
        .get("fast_path")
        .is_none());

    // 2. Migration, security, and multi-service briefs stay on the full path.
    for (idx, excluded_brief) in [
        "Run a SQLite schema migration for orders.",
        "Fix XSS security vulnerability in markdown preview.",
        "Coordinate multi-service checkout between billing and inventory.",
    ]
    .iter()
    .enumerate()
    {
        let s = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "issue_id": format!("ISSUE-EXC-{idx}"),
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                    "brief": excluded_brief,
                    "dry_run": true,
                }),
                "local:test",
            )
            .unwrap();
        let ids = stage_ids(&s);
        assert!(
            !ids.contains(&"brief".to_owned()),
            "excluded brief `{excluded_brief}` got fast path: {ids:?}"
        );
        assert!(ids.contains(&"research".to_owned()));
    }

    // 3. `input.size = "large"` falls through to the heuristic: on a small repo with a short
    // brief (and no excluded work), the real evidence still activates the `brief` fast path.
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-LRG-FALLTHROUGH",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting helper.",
                "input": {"size": "large"},
                "dry_run": true,
            }),
            "local:test",
        )
        .unwrap();
    let ids = stage_ids(&s);
    assert_eq!(
        ids[0], "brief",
        "size=large on a small repo + short brief should still get fast path: {ids:?}"
    );
    assert!(
        !ids.contains(&"plan".to_owned()),
        "expected brief stage instead of full plan: {ids:?}"
    );

    // 4. Repository with > 300 tracked files stays on the full path.
    let (h_big, big_repo) = Harness::new().with_git();
    let dir = big_repo.join("files");
    std::fs::create_dir(&dir).unwrap();
    for i in 0..301 {
        std::fs::write(dir.join(format!("f{i:03}.txt")), "x\n").unwrap();
    }
    git(&big_repo, &["add", "-A"]);
    git(
        &big_repo,
        &["commit", "-q", "--no-verify", "-m", "301 files"],
    );
    let wf_big = open_with_fast_path(&h_big);
    let s = wf_big
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-BIG-REPO",
                "project_id": "proj",
                "repo_path": big_repo.to_string_lossy(),
                "brief": "Add a greeting helper.",
                "dry_run": true,
            }),
            "local:test",
        )
        .unwrap();
    let ids = stage_ids(&s);
    assert!(
        !ids.contains(&"brief".to_owned()),
        "301+ file repo got fast path: {ids:?}"
    );
    assert!(ids.contains(&"plan".to_owned()));
}

/// Commit 4 (c): the `ux_design` stage is not inserted on the fast path, even when the
/// request mentions UI and the repo is a frontend project.
#[test]
fn ux_design_stage_is_not_inserted_on_fast_path() {
    let (h, repo) = Harness::new().with_git();
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(repo.join("src/Settings.svelte"), "<main>Settings</main>\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "ui repo"]);

    let wf = open_with_fast_path(&h);
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-UX-FP",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Redesign the settings screen button.",
                "dry_run": true,
            }),
            "local:test",
        )
        .unwrap();
    let ids = stage_ids(&s);
    assert_eq!(ids[0], "brief", "stages: {ids:?}");
    assert!(
        !ids.contains(&"ux_design".to_owned()),
        "ux_design should not be inserted on fast path: {ids:?}"
    );
    for old in ["research", "ambiguity", "plan", "test_spec"] {
        assert!(
            !ids.contains(&old.to_owned()),
            "unexpected {old} in {ids:?}"
        );
    }
}

/// Commit 4 (Orchestrator `input.size`): the Orchestrator can pass `input.size = "small"` on
/// `workflow.start` without it being rejected or stripped, activating the fast path.
#[test]
fn orchestrator_size_small_passes_through_and_activates_fast_path() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_fast_path(&h);
    let project_repo = repo.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(project_repo.clone()))));

    // Script the Orchestrator to start a dry-run workflow with `input.size = "small"` even
    // though the brief is over the length limit, proving `input.size` is preserved and honored.
    let long_brief = format!(
        "Add greeting helper. {}",
        "x".repeat(tamma_workflows::fast_path::MAX_BRIEF_CHARS + 100)
    );
    h.chat.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({
                "definition_id": "adl.issue-to-pr",
                "brief": long_brief,
                "dry_run": true,
                "input": {"size": "small"},
            }),
        }],
        provider_instance_id: Some("test-chat".into()),
        output_tokens: 10,
    });
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Started dry run.".into(),
        tool_calls: vec![],
        provider_instance_id: Some("test-chat".into()),
        output_tokens: 5,
    });

    let reply = wf
        .orc_chat(
            json!({
                "project_id": "proj",
                "text": "Start a small task dry run.",
            }),
            "local:test",
        )
        .unwrap();
    let tool_result = &reply["tool_results"][0];
    assert_eq!(tool_result["status"], "completed", "{reply}");
    let wf_id = tool_result["result"]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing workflow_id: {tool_result}"));
    let st = common::status(&wf, wf_id);
    let ids = stage_ids(&st);
    assert_eq!(
        ids[0], "brief",
        "orchestrator size=small did not activate fast path: {ids:?}"
    );
    let params = workflow_params(&h, wf_id);
    assert_eq!(params["fast_path"], json!(true), "{params}");
    assert_eq!(params["input"]["size"], json!("small"), "{params}");
}

/// Commit 5: `inputs`, `role_prompts`, stage label, and `open_points` gate all cover `brief`.
#[test]
fn brief_inputs_prompt_label_and_open_points_gate() {
    use tamma_workflows::inputs::{needs, of_stage, InputKind};

    assert_eq!(
        needs("adl.issue-to-pr", "brief"),
        &[
            InputKind::Request,
            InputKind::Answers,
            InputKind::Requirements,
            InputKind::Investigation
        ]
    );
    assert_eq!(of_stage("brief"), Some(InputKind::Plan));

    let prompt = tamma_workflows::role_prompts::stage_prompt("brief", false)
        .expect("brief stage must map to a role prompt");
    assert_eq!(
        (prompt.role, prompt.action),
        ("architect", "plan-system-design")
    );

    // Open points in approved requirements must gate the `brief` stage before calling the agent.
    let (h, repo) = Harness::new().with_git();
    let model = Arc::new(ReqModel::default());
    let mut cfg = h.config();
    cfg.requirements.gate_work = true;
    cfg.fast_path = true;
    cfg.ports.requirements = model.clone();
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

    let ledger = asked::build(&[Source {
        id: "msg-op".into(),
        kind: SourceKind::Message,
        text: "Add greeting helper.".into(),
    }]);
    let asks: Vec<String> = ledger.items.iter().map(|i| i.id.clone()).collect();
    model.push(
        "write",
        json!({
            "issueId": "local",
            "criteria": [
                {"id": "AC-1", "form": "checklist", "statement": "Greets caller.", "asks": asks}
            ],
            "summary": "Add greeting helper.",
            "outOfScope": [],
            "assumptions": ["Greeting locale is still open, must not be guessed."]
        }),
    );
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "title": "Add greeting",
                "brief": "Add greeting helper.",
                "input": {
                    "original_request": "Add greeting helper.",
                    "request_messages": [{"id": "msg-op", "text": "Add greeting helper."}],
                },
                "requirements": {"origin": "chat", "request_id": "msg-op"},
            }),
            "local:test",
        )
        .unwrap();
    let work_id = started["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(stage_ids(&started)[0], "brief");

    let runs = wf.requirements_list(json!({"open_only": false})).unwrap();
    let req_run_id = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == work_id.as_str())
        .unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let req = wf.requirements_get(json!({"run_id": req_run_id})).unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.requirements_respond(
        json!({
            "run_id": req_run_id,
            "wait_id": req["wait"]["wait_id"],
            "choice": "approve",
        }),
        "local:test",
    )
    .unwrap();

    // The run must wait on the open-points card BEFORE running the `brief` agent turn.
    let st = common::status(&wf, &work_id);
    assert_eq!(st["status"], "waiting", "{st}");
    assert!(
        work_brief_calls(&h).is_empty(),
        "open_points must block `brief` before agent turn"
    );
    let task = pending_task(&wf, &work_id);
    assert_eq!(task["kind"], "clarification", "{task}");
    assert_eq!(task["title"], "Open points in the requirements", "{task}");

    // And the subthread spawn recorded the human-readable "Work brief" stage label.
    let spawns = h.events_of("SUBTHREAD.SPAWN.RECORDED");
    assert!(
        spawns
            .iter()
            .any(|e| e["subThreadId"] == format!("{work_id}:brief") && e["title"] == "Work brief"),
        "expected Work brief subthread title in {spawns:?}"
    );
}

/// Finding 1: answering a clarification card opened by `brief` re-runs `brief` with the
/// person's answers and splits the revised post-clarification plan/testSpec, without looping
/// even if the revised brief echoes the already-answered ambiguity.
#[test]
fn brief_clarification_answers_rerun_brief_and_split_revised_plan_without_looping() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_fast_path(&h);
    wf.set_kicker(Arc::new(|_| {}));

    let question = "Should empty input return an error or default text?";
    let mut round0 = examples::valid_example(K::WorkBrief);
    round0["plan"]["summary"] = json!("Stale pre-clarification plan.");
    round0["ambiguity"] = json!({
        "score": 0.75,
        "threshold": 0.5,
        "recommendation": "clarify",
        "ambiguities": [{
            "id": "amb-q1",
            "kind": "requirement",
            "description": question,
            "impact": "high"
        }]
    });

    // Round 1 revises the plan/testSpec using the person's answer; it also repeats the
    // already-settled ambiguity description to prove open_clarification does not loop.
    let mut round1 = examples::valid_example(K::WorkBrief);
    round1["plan"]["summary"] = json!("Revised post-clarification plan: return default text.");
    round1["testSpec"]["cases"][0]["expected"] = json!("Empty input returns default text 'hello'.");
    round1["ambiguity"] = json!({
        "score": 0.75,
        "threshold": 0.5,
        "recommendation": "clarify",
        "ambiguities": [{
            "id": "amb-q1",
            "kind": "requirement",
            "description": question,
            "impact": "high"
        }]
    });

    h.agent.push_body(K::WorkBrief, round0);
    h.agent.push_body(K::WorkBrief, round1.clone());

    let run = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-CLARIFY-RERUN",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "brief": "Add a greeting helper.",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    install_brief_stage(&h, &id);
    wf.drive(&id).unwrap();

    let task = pending_task(&wf, &id);
    assert_eq!(task["kind"], "clarification", "{task}");

    respond(
        &wf,
        &task,
        "accept",
        json!({
            "answers": [{
                "questionId": "amb-q1",
                "answer": "Return default text 'hello'."
            }]
        }),
    );

    let st = common::status(&wf, &id);
    common::assert_ended(&st);

    let calls = work_brief_calls(&h);
    assert_eq!(
        calls.len(),
        2,
        "brief must re-run after clarification answers"
    );
    assert!(
        calls[1]
            .review_notes
            .iter()
            .any(|n| n.contains("Return default text 'hello'.")),
        "round 1 brief did not receive clarification answer: {:?}",
        calls[1].review_notes
    );
    assert!(
        calls[1].previous.is_some(),
        "round 1 brief should see previous draft"
    );

    let plan_id = st["accepted"]["plan"].as_str().unwrap();
    let plan_doc = wf.document_get(json!({"document_id": plan_id})).unwrap();
    assert_eq!(
        plan_doc["envelope"]["body"]["summary"],
        "Revised post-clarification plan: return default text."
    );
    let ts_id = st["accepted"]["test_spec"].as_str().unwrap();
    let ts_doc = wf.document_get(json!({"document_id": ts_id})).unwrap();
    assert_eq!(
        ts_doc["envelope"]["body"]["cases"][0]["expected"],
        "Empty input returns default text 'hello'."
    );
}

/// Finding 2: accepting a `WorkBrief` with `ux` enforces the stricter `doc.accept.ux_spec`
/// threshold (level 55) rather than `doc.accept.plan` (level 45). At dial 50, a `WorkBrief`
/// with `ux` pauses for human acceptance while a backend-only `WorkBrief` auto-accepts.
#[test]
fn brief_with_ux_requires_acceptance_at_dial_50() {
    let (h, repo) = Harness::new().with_git();
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("index.html"),
        "<!doctype html><html lang=\"en\"><body><main><h1>Fixture</h1><button type=\"button\">Save</button></main></body></html>\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/theme.css"),
        ":root { --fixture-accent: #315b7d; }\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/FixtureButton.svelte"),
        "<button class=\"fixture-button\"><slot /></button>\n",
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "ui fixture"]);

    let wf = open_with_fast_path(&h);
    wf.governance_dial_set(json!({"value": 50}), "local:test")
        .unwrap();

    // 1. Backend-only WorkBrief (no `ux`): level 45 <= dial 50 -> auto-accepts.
    h.agent
        .push_body(K::WorkBrief, examples::valid_example(K::WorkBrief));
    let backend_id = start_brief_only(&h, &wf, Some(&repo));
    wf.drive(&backend_id).unwrap();
    common::assert_ended(&common::status(&wf, &backend_id));

    // 2. WorkBrief with `ux`: `doc.accept.ux_spec` is level 55 > dial 50 -> waits for person.
    let mut ui_body = examples::valid_example(K::WorkBrief);
    ui_body["plan"]["tasks"][0]["files"] = json!(["src/FixtureButton.svelte"]);
    ui_body["ux"] = design_brief();
    h.agent.push_body(K::WorkBrief, ui_body);
    let ui_id = start_brief_only(&h, &wf, Some(&repo));
    wf.drive(&ui_id).unwrap();

    let st = common::status(&wf, &ui_id);
    assert_eq!(st["status"], "waiting", "{st}");
    let task = pending_task(&wf, &ui_id);
    assert_eq!(task["kind"], "acceptance", "{task}");
    let routed = h.events_of("ORC.ACCEPTANCE.ROUTED");
    assert!(
        routed.iter().any(|e| {
            e["workflowId"] == ui_id.as_str()
                && e["decision"] == "route_human"
                && e["action"] == "document-type:ux-spec"
                && e["threshold"] == 55
        }),
        "expected ORC.ACCEPTANCE.ROUTED with ux-spec threshold 55, got {routed:?}"
    );
}

/// Finding 3: `fast_path`'s git tracked-file probe uses `SAFE_OPTIONS` and must never execute
/// a malicious `core.fsmonitor` configured in `.git/config`.
#[test]
fn fast_path_tracked_file_count_does_not_execute_fsmonitor() {
    let (h, repo) = Harness::new().with_git();
    let marker = h.base.join("fsmonitor-executed.marker");
    let hook_cmd = format!("sh -c 'touch \"{}\"'", marker.display());
    git(&repo, &["config", "core.fsmonitor", &hook_cmd]);

    let wf = open_with_fast_path(&h);
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-FSMON-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting helper.",
                "dry_run": true,
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(stage_ids(&s)[0], "brief", "{s}");
    assert!(
        !marker.exists(),
        "core.fsmonitor must not execute during fast_path::apply"
    );
}

/// Finding 4: `document.validate` and `document.register` enforce `WorkBrief` prompt budgets
/// (48 KiB per `plan`/`testSpec` and 192 KiB whole document), and repair retains `WorkBrief`
/// drafts larger than 64 KiB up to `MAX_WORK_BRIEF_BYTES`.
#[test]
fn work_brief_prompt_budget_enforced_in_document_validate_and_repair_retains_large_drafts() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    // 1. Plan > 48 KiB inside WorkBrief -> PLAN.TOO_LARGE at /plan in document.validate & register.
    let mut big_plan = examples::valid_example(K::WorkBrief);
    big_plan["plan"]["tasks"] = json!((0..30)
        .map(|i| json!({
            "id": format!("P{i}"),
            "title": format!("Task {i}"),
            "files": ["src/auth/refresh.ts"],
            "testIntent": "x".repeat(1800),
            "dependsOn": [],
        }))
        .collect::<Vec<_>>());
    big_plan["testSpec"]["cases"][0]["taskId"] = json!("P0");
    big_plan["testSpec"]["cases"][1]["taskId"] = json!("P1");

    let val = wf
        .document_validate(json!({"document_type": "work-brief", "body": big_plan}))
        .unwrap();
    assert_eq!(val["ok"], false, "{val}");
    assert!(
        val["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "PLAN.TOO_LARGE" && v["pointer"] == "/plan"),
        "expected PLAN.TOO_LARGE at /plan, got {val}"
    );
    let reg = wf.document_register(json!({
        "document_type": "work-brief",
        "issue_id": "ISSUE-BUDGET",
        "body": big_plan,
    }));
    assert!(
        reg.is_err(),
        "register must reject >48 KiB plan in WorkBrief"
    );

    // 2. Oversized findings pushing whole WorkBrief > 192 KiB -> WORK_BRIEF.TOO_LARGE.
    let mut big_brief = examples::valid_example(K::WorkBrief);
    big_brief["findings"]["evidence"] = json!((0..30)
        .map(|i| json!({"id": format!("E{i}"), "source": {"kind": "file", "ref": format!("src/f{i}.rs")}}))
        .collect::<Vec<_>>());
    big_brief["findings"]["findings"] = json!((0..30)
        .map(|i| json!({
            "id": format!("F{i}"),
            "rank": i + 1,
            "title": format!("Finding {i}"),
            "detail": "d".repeat(7000),
            "score": 0.5,
            "evidenceIds": [format!("E{i}")],
        }))
        .collect::<Vec<_>>());
    let val = wf
        .document_validate(json!({"document_type": "work-brief", "body": big_brief}))
        .unwrap();
    assert_eq!(val["ok"], false, "{val}");
    assert!(
        val["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "WORK_BRIEF.TOO_LARGE"),
        "expected WORK_BRIEF.TOO_LARGE, got {val}"
    );

    // 3. A ~75 KiB invalid WorkBrief (> 64 KiB, <= 192 KiB) is retained in `previous` on repair.
    let mut repairable = examples::valid_example(K::WorkBrief);
    repairable["findings"]["evidence"] = json!((0..12)
        .map(|i| json!({"id": format!("E{i}"), "source": {"kind": "file", "ref": format!("src/f{i}.rs")}}))
        .collect::<Vec<_>>());
    repairable["findings"]["findings"] = json!((0..12)
        .map(|i| json!({
            "id": format!("F{i}"),
            "rank": i + 1,
            "title": format!("Finding {i}"),
            "detail": "d".repeat(6500),
            "score": 0.5,
            "evidenceIds": [format!("E{i}")],
        }))
        .collect::<Vec<_>>());
    repairable["testSpec"]["cases"][0]["taskId"] = json!("NO-SUCH-TASK");
    let raw_len = serde_json::to_string(&repairable).unwrap().len();
    assert!(
        raw_len > 64 * 1024 && raw_len <= 192 * 1024,
        "len={raw_len}"
    );

    h.agent.push_body(K::WorkBrief, repairable);
    h.agent
        .push_body(K::WorkBrief, examples::valid_example(K::WorkBrief));
    let id = start_brief_only(&h, &wf, None);
    wf.drive(&id).unwrap();

    let calls = work_brief_calls(&h);
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].previous.is_some(),
        "75 KiB WorkBrief draft must be kept in previous on repair turn"
    );
}

/// Finding 5: `validate_work_brief` emits canonical `SHAPE.UNRECOGNIZED_KEYS` /
/// `SHAPE.INVALID_TYPE` codes and validates `testSpec.cases[].taskId` even when `plan.tasks`
/// is empty.
#[test]
fn brief_emits_canonical_shape_codes_and_checks_empty_plan_tasks() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    // 1. Extra top-level key + missing required field -> canonical SHAPE codes.
    let mut bad_top = examples::valid_example(K::WorkBrief);
    bad_top.as_object_mut().unwrap().remove("ambiguity");
    bad_top["bogusKey"] = json!(true);
    h.agent.push_body(K::WorkBrief, bad_top);
    // 2. Empty plan.tasks -> still checks testSpec.cases[0].taskId (TEST_SPEC.UNKNOWN_TASK).
    let mut empty_tasks = examples::valid_example(K::WorkBrief);
    empty_tasks["plan"]["tasks"] = json!([]);
    h.agent.push_body(K::WorkBrief, empty_tasks);
    h.agent
        .push_body(K::WorkBrief, examples::valid_example(K::WorkBrief));

    let id = start_brief_only(&h, &wf, None);
    wf.drive(&id).unwrap();

    let calls = work_brief_calls(&h);
    assert_eq!(calls.len(), 3);

    let v1 = &calls[1].violations;
    assert!(
        v1.iter()
            .any(|v| v.code == "SHAPE.UNRECOGNIZED_KEYS" && v.pointer.is_empty()),
        "expected SHAPE.UNRECOGNIZED_KEYS at root, got {v1:?}"
    );
    assert!(
        v1.iter()
            .any(|v| v.code == "SHAPE.INVALID_TYPE" && v.pointer == "/ambiguity"),
        "expected SHAPE.INVALID_TYPE at /ambiguity, got {v1:?}"
    );

    let v2 = &calls[2].violations;
    assert!(
        v2.iter().any(|v| {
            v.code == "TEST_SPEC.UNKNOWN_TASK" && v.pointer == "/testSpec/cases/0/taskId"
        }),
        "expected TEST_SPEC.UNKNOWN_TASK with empty plan.tasks, got {v2:?}"
    );
}
