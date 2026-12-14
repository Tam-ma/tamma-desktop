//! A Tamma AI run that pauses for the person's answer is never a silent wait: the
//! Orchestrator says so in the chat, once per run (benchmark 2026-12-14: a full run sat at
//! "plan" for ten minutes with its question visible only in Settings).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_workflows::{engine::WorkflowRow, service::CloudPlanner, Result};

/// A cloud run that waits on a person for a few polls, then completes.
struct WaitsThenCompletes(Mutex<Vec<&'static str>>);

impl CloudPlanner for WaitsThenCompletes {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, _: &WorkflowRow, _: &str) -> Result<String> {
        Ok("server-run".into())
    }
    fn status(&self, run_id: &str) -> Result<String> {
        assert_eq!(run_id, "server-run");
        let mut left = self.0.lock().unwrap();
        Ok(if left.is_empty() {
            "completed"
        } else {
            left.remove(0)
        }
        .to_owned())
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_tamma_ai_run_waiting_for_the_person_is_said_once_in_the_chat() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.set_cloud_planner(Arc::new(WaitsThenCompletes(Mutex::new(vec![
        "running",
        "awaiting_human",
        "awaiting_human",
        "awaiting_human",
    ]))));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let _ = wf.workflow_start(
        json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
            "project_id":"shop","brief":"Add the invoice export.","test_command":["cargo","test"]}),
        "local:test",
    );
    let waiting: Vec<_> = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|m| m["kind"] == "tamma_ai.waiting")
        .collect();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0]["projectId"], "shop");
    assert_eq!(waiting[0]["runId"], "server-run");
    let text = waiting[0]["text"].as_str().unwrap();
    assert!(text.contains("waiting for your answer"), "{text}");
    assert!(text.contains("Runs waiting on an answer"), "{text}");
}

#[test]
fn a_tamma_ai_run_that_never_waits_posts_no_waiting_notice() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.set_cloud_planner(Arc::new(WaitsThenCompletes(Mutex::new(vec!["running"]))));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let _ = wf.workflow_start(
        json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
            "project_id":"shop","brief":"Add the invoice export.","test_command":["cargo","test"]}),
        "local:test",
    );
    assert!(h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .all(|m| m["kind"] != "tamma_ai.waiting"));
}
