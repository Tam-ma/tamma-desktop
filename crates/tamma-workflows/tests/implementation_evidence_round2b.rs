//! An implementation without a structured report is reviewed using the sealed tree and runner output.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use std::sync::Arc;
use tamma_workflows::ports::{
    ImplementPhase, ImplementReport, ImplementRequest, Implementer, PortError,
};

#[derive(Debug)]
struct NoReport;
impl Implementer for NoReport {
    fn implement(&self, req: &ImplementRequest) -> Result<ImplementReport, PortError> {
        let (file, body) = match req.phase {
            ImplementPhase::Red => (
                "invoice_test.rs",
                "#[test]\nfn invoice_total() { assert_eq!(total(), 3); }",
            ),
            ImplementPhase::Green => ("invoice.rs", "pub fn total() -> i32 { 3 }"),
            ImplementPhase::Fix => ("invoice.rs", "pub fn total() -> i32 {\n    3\n}\n"),
        };
        std::fs::write(req.worktree_path.join(file), body).unwrap();
        Ok(ImplementReport {
            derived: true,
            provider: Some("fixture".into()),
            provider_instance_id: Some("editor".into()),
            models: tamma_workflows::ports::TurnModels::new(None, Some("model"), None),
            changed_files: vec![],
            summary: String::new(),
            needs_person: None,
        })
    }
}

#[test]
fn the_reviewer_receives_files_from_git_and_the_outcomes_of_the_actual_test_and_lint_commands() {
    let (h, repo) = common::Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.implementer = Arc::new(NoReport);
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    wf.set_project_config(Arc::new(|_|Ok(json!({"test_command":["cargo","test"],"lint_command":["cargo","clippy"],"confirmed_commands":[["cargo","test"],["cargo","clippy"]]}))));
    h.runner.outcomes(&[false, true, false, true, true]);
    let run=wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"shop","repo_path":repo,"brief":"Correct invoice totals.",
        "test_command":["cargo","test"],"lint_command":["cargo","clippy"]}),"local:test").unwrap();
    let saved = common::status(&h.open(), run["workflow_id"].as_str().unwrap());
    let change = &saved["outputs"]["implement"];
    assert_eq!(
        change["red"]["changed_files"],
        json!(["invoice_test.rs"]),
        "{change}"
    );
    assert_eq!(
        change["red"]["summary"],
        "Derived from 1 changed files. Tests failed. Lint not run."
    );
    assert_eq!(
        change["green"]["changed_files"],
        json!(["invoice.rs", "invoice_test.rs"])
    );
    assert_eq!(change["green"]["failed_check"], "lint");
    assert_eq!(
        change["green"]["summary"],
        "Derived from 2 changed files. Tests passed. Lint failed."
    );
    let verification = &change["fixes"][0]["verification"];
    assert_eq!(
        verification["summary"],
        "Derived from 2 changed files. Tests passed. Lint passed."
    );
    let head = change["head"].as_str().unwrap();
    assert_eq!(
        common::git(&repo, &["show", &format!("{head}:invoice.rs")]),
        "pub fn total() -> i32 {\n    3\n}"
    );
    assert!(h.agent.calls().iter().any(|call| call
        .subject
        .as_ref()
        .is_some_and(|s| s.kind == "diff" && s.revision == head)));
}

#[test]
fn implementation_stops_before_edits_when_the_saved_workspace_or_revision_is_unavailable() {
    use rusqlite::{params, Connection};
    use tamma_workflows::engine::{definition, StageDef};
    for missing_workspace in [true, false] {
        let (h, repo) = common::Harness::new().with_git();
        let wf = h.open();
        wf.set_kicker(Arc::new(|_| {}));
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        let started=wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","repo_path":repo,"test_command":["cargo","test"],
            "brief":"Correct invoice totals.","wait":false}),"local:test").unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        let graph = definition("adl.issue-to-pr").unwrap().stages;
        let index = graph
            .iter()
            .position(|s| matches!(s, StageDef::Implement { .. }))
            .unwrap();
        let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute("UPDATE workflows SET graph=?2,stage_index=?3,params=json_set(params,'$.base_ref','previous-invoice-release') WHERE workflow_id=?1",
            params![id,json!(graph).to_string(),index]).unwrap();
        let mut cfg = h.config();
        if missing_workspace {
            cfg.ports.workspace = None;
        }
        let reopened = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
        reopened.set_project_config(Arc::new(|_| {
            Ok(json!({"test_command":["cargo","test"],"confirmed_commands":[["cargo","test"]]}))
        }));
        reopened.drive(id).unwrap();
        let state = common::status(&reopened, id);
        let reason = if missing_workspace {
            "IMPLEMENT.WORKSPACE.UNAVAILABLE"
        } else {
            "IMPLEMENT.GIT.FAILED"
        };
        assert_eq!(state["escalation"]["code"], reason, "{state}");
        assert!(state["outputs"]["implement"]["head"].is_null());
        assert!(h.implementer.calls().is_empty());
        assert!(h.forge.performed().is_empty());
    }
}

#[test]
fn the_evidence_folder_shows_a_timed_out_command_and_only_current_verification_before_merge() {
    use tamma_workflows::engine::{definition, StageDef};
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let graph = definition("adl.issue-to-pr").unwrap().stages;
    let implement = graph
        .iter()
        .position(|s| matches!(s, StageDef::Implement { .. }))
        .unwrap();
    let merge = graph
        .iter()
        .position(|s| s.action_key() == "effect:forge.pr.merge")
        .unwrap();
    let mut after_merge = graph.clone();
    // Imported workflows can include a reporting stage after the merge stage.
    after_merge.push(StageDef::Cloud {
        playbook: "invoice-report".into(),
    });
    let outputs = json!({"implement":{"head":"reviewed-head","lint":{"exit_code":null,"timed_out":true,"output_tail":"lint exceeded time"}},
        "done_evidence":{"revision":"landed-head","summary":"checked landed checkout"},
        "premerge_check":{"revision":"outdated-head","lint":{"exit_code":0,"output_tail":"from an earlier revision"}}});
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (stage, merged) in [(implement + 1, false), (merge + 1, true)] {
        db.execute(
            "UPDATE workflows SET graph=?2,stage_index=?3,outputs=?4 WHERE workflow_id=?1",
            rusqlite::params![
                id,
                json!(after_merge).to_string(),
                stage,
                outputs.to_string()
            ],
        )
        .unwrap();
        let folder = wf.run_evidence(id).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join("checks/implement-lint.txt")).unwrap(),
            "exit code: none\ntimed out: true\n\nlint exceeded time"
        );
        assert!(!folder.join("checks/premerge_check-lint.txt").exists());
        let done = folder.join("done-evidence.json");
        assert_eq!(done.is_file(), merged);
        if merged {
            let kept: serde_json::Value =
                serde_json::from_slice(&std::fs::read(done).unwrap()).unwrap();
            assert_eq!(kept, outputs["done_evidence"]);
        }
    }
}

#[test]
fn a_failing_review_fix_passes_both_the_diagnosis_and_the_still_open_issue_to_the_next_fix() {
    use tamma_workflows::{documents::DocumentTypeKey as K, ports::Scripted};
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/invoices.rs", "#[test] fn total_in_cents() {}")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[("invoices.rs", "fn total() -> i32 { 1 }")],
    );
    h.implementer.on(
        ImplementPhase::Fix,
        &[("invoices.rs", "fn total() -> i32 { 2 }")],
    );
    h.implementer.on(
        ImplementPhase::Fix,
        &[("invoices.rs", "fn total() -> i32 { 3 }")],
    );
    h.runner.outcomes(&[false, true, false, true]);
    let issue = json!({"id":"cents","severity":"major","category":"correctness","description":"Preserve fractional tax.","proposedAction":"Add the tax in cents."});
    for (verdict, issues) in [
        ("approve", vec![]),
        ("request_changes", vec![issue]),
        ("approve", vec![]),
    ] {
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: verdict.into(),
                issues,
            },
        );
    }
    let run=wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"shop","brief":"Correct invoice tax.","repo_path":repo,"test_command":["cargo","test"]}),"local:test").unwrap();
    let saved = common::status(&h.open(), run["workflow_id"].as_str().unwrap());
    let calls: Vec<_> = h
        .implementer
        .calls()
        .into_iter()
        .filter(|c| c.phase == ImplementPhase::Fix)
        .collect();
    assert_eq!(calls.len(), 2, "{saved}");
    let review = calls[0].diagnosis.as_ref().unwrap();
    assert_eq!(review["issues"][0]["id"], "cents");
    assert_eq!(calls[1].open_review.as_ref(), Some(review));
    assert_ne!(calls[1].diagnosis.as_ref(), Some(review));
    let prompt = calls[1].render_prompt();
    assert!(prompt.contains("Preserve fractional tax."));
    assert!(
        calls[1]
            .checks
            .as_deref()
            .is_some_and(|s| s.contains("failed")),
        "{prompt}"
    );
    assert!(saved["outputs"]["implement"]["fixes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["diagnosis_id"].is_string() && f["passed"] == true));
}
