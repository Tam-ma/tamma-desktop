//! An implementation without a structured report is reviewed using the sealed tree and runner output.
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
            model: Some("model".into()),
            changed_files: vec![],
            summary: String::new(),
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
