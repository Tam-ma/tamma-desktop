//! Small-task fast path (`WorkBrief` / `brief` stage) validation tests.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use common::{design_brief, git, pending_task, Harness};
use serde_json::{json, Value};
use tamma_workflows::asked::{self, Source, SourceKind};
use tamma_workflows::documents::{examples, DocumentTypeKey as K, ReferenceSets};
use tamma_workflows::engine::StageDef;
use tamma_workflows::lifecycle::{Settle, StageSpec};
use tamma_workflows::ports::{ImplementPhase, PortError};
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

fn brief_stage() -> StageDef {
    StageDef::Lifecycle {
        spec: Box::new(StageSpec {
            stage_id: "brief".into(),
            document_type: K::WorkBrief,
            role: "planner".into(),
            action: "plan-work".into(),
            brief: "Produce the combined findings, clarity check, plan, test specification, and optional UX brief.".into(),
            input_stages: vec![],
            reviewers: 0,
            subject: None,
            refs: ReferenceSets::default(),
            settle: Some(Settle::Team),
        }),
        review_of: None,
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

    let runs = wf
        .requirements_list(json!({"open_only": false}))
        .unwrap();
    let req_run_id = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == work_id.as_str())
        .unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let req = wf
        .requirements_get(json!({"run_id": req_run_id}))
        .unwrap();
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

/// Case 2: a changed exact string in `testSpec` is sent back with `ASKED.EXACT_CHANGED`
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
        "expected ASKED.EXACT_CHANGED under /testSpec, got {repair_violations:?}"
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
    graph.retain(|s| !matches!(s.id(), "research" | "ambiguity" | "plan" | "test_spec" | "ux_design"));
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
        assert_eq!(doc["envelope"]["documentType"], expected_wire, "{stage_key}");
        assert_eq!(doc["envelope"]["body"], body[field], "{stage_key}");
    }
    assert!(st["accepted"].get("ux_design").is_none());
    assert_eq!(st["outputs"]["ux_design"]["not_applicable"], true);

    // Implement ran cleanly and passed InputSet::enforce with the split plan and test spec.
    let impl_calls = h.implementer.calls();
    assert!(!impl_calls.is_empty(), "implement stage must run after split");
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
    std::fs::write(repo.join("index.html"), "<main>Fixture</main>\n").unwrap();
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
    assert!(kinds.contains(&"design"), "implement:red missing design: {red}");
}
