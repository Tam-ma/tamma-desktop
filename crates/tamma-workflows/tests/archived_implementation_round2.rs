//! Restarting a failed implementer must restore its actual work in the managed checkout.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{git, Harness};
use serde_json::json;
use std::sync::Arc;
use tamma_workflows::ports::{ImplementReport, ImplementRequest, Implementer, PortError};

#[derive(Debug)]
struct Interrupted;

impl Implementer for Interrupted {
    fn implement(&self, request: &ImplementRequest) -> Result<ImplementReport, PortError> {
        std::fs::write(
            request.worktree_path.join("progress.txt"),
            "kept for the next attempt\n",
        )
        .unwrap();
        Err(PortError::fatal("interrupted before the first check"))
    }
}

#[test]
fn resuming_a_failed_implementation_restores_the_archived_files_and_checkpoint_id() {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.implementer = Arc::new(Interrupted);
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({
            "test_command":["cargo","test"],"confirmed_commands":[["cargo","test"]]
        }))
    }));
    let failed = wf
        .workflow_start(
            json!({
                "definition_id":"adl.issue-to-pr","project_id":"shop","repo_path":repo,
                "brief":"Update the greeting", "test_command":["cargo","test"]
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(failed["status"], "failed", "{failed}");
    let id = failed["workflow_id"].as_str().unwrap();
    let archive = &failed["escalation"];
    let cp = archive["checkpoint_id"].as_str().unwrap();
    let worktree_id = archive["archived_worktree"]["worktree_id"]
        .as_str()
        .unwrap();
    let ws = h.workspace.as_ref().unwrap();
    assert!(ws.get(worktree_id).is_err());
    drop(wf);
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let resumed = wf
        .workflow_resume(json!({"workflow_id":id,"wait":false}), "local:test")
        .unwrap();
    assert_eq!(resumed["status"], "running");
    assert_eq!(resumed["outputs"]["implement"]["failure_baseline"], cp);
    let path = ws.active_path(worktree_id).unwrap();
    assert_eq!(
        std::fs::read_to_string(path.join("progress.txt")).unwrap(),
        "kept for the next attempt\n"
    );
    assert!(!repo.join("progress.txt").exists());
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}

#[test]
fn an_unconfigured_planner_or_implementer_reports_the_missing_role_and_delivers_nothing() {
    use tamma_workflows::ports::{UnavailableAgent, UnavailableImplementer};
    for (definition, expected) in [
        (
            "adl.plan",
            "no provider account is available for workflow agents",
        ),
        (
            "adl.issue-to-pr",
            "no coding agent is bound to worktree implementation stages",
        ),
    ] {
        let (h, repo) = Harness::new().with_git();
        let mut cfg = h.config();
        if definition == "adl.plan" {
            cfg.ports.agent = Arc::new(UnavailableAgent);
        } else {
            cfg.ports.implementer = Arc::new(UnavailableImplementer);
        }
        let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        wf.set_project_config(Arc::new(|_| {
            Ok(json!({"test_command":["cargo","test"],"confirmed_commands":[["cargo","test"]]}))
        }));
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let run = wf.workflow_start(json!({"definition_id":definition,"project_id":"shop","repo_path":repo,"brief":"Update the greeting."}),"local:test").unwrap();
        let saved = common::status(&h.open(), run["workflow_id"].as_str().unwrap());
        assert_eq!(saved["status"], "failed", "{saved}");
        assert!(
            saved["escalation"]["message"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{saved}"
        );
        assert!(saved["outputs"].get("pr").is_none());
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    }
}
