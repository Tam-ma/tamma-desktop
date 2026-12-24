//! #1116 review, L1: Tamma AI work whose debug hunt starts on this computer (not signed in, so
//! the run is local) while the store turned `adl.debug` off waits the same way local work
//! does: parked on `flow_off`, its request kept, and started again once debugging is on.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_workflows::{engine::WorkflowRow, service::CloudPlanner, Result, Workflows};

/// A cloud host whose start is the local debug start refused while debugging is off, until
/// `on`; then it starts `server-run`, and the daemon is stopping on the first poll.
struct DebugHost {
    on: Mutex<bool>,
    started: Mutex<Vec<WorkflowRow>>,
}

impl CloudPlanner for DebugHost {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        self.started.lock().unwrap().push(row.clone());
        if !*self.on.lock().unwrap() {
            return Err(tamma_workflows::WorkflowError::new(
                tamma_core::ErrorCode::Conflict,
                "Debugging is switched off in Tamma's flow store at the moment.",
            )
            .with_data(json!({"code": "DEVRUN.FLOW.TURNED_OFF",
                              "flow_id": "adl.debug", "run": "debug"})));
        }
        Ok("server-run".into())
    }
    fn status(&self, _: &str) -> Result<String> {
        Err(tamma_workflows::WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            tamma_workflows::ports::DAEMON_STOPPING,
            "Restart",
        ))
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

fn debug_off() -> tamma_workflows::shared_flows::Loaded {
    tamma_workflows::shared_flows::Loaded {
        turned_off: ["adl.debug".to_owned()].into(),
        ..Default::default()
    }
}

#[test]
fn tamma_ai_work_whose_local_debug_start_is_refused_as_off_waits_and_goes_on() {
    let (h, repo) = common::Harness::new().with_git();
    let cloud = Arc::new(DebugHost {
        on: Mutex::new(false),
        started: Mutex::new(Vec::new()),
    });
    let wf: Workflows = h.open();
    wf.set_shared_flows(debug_off());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let _ = wf.workflow_start(
        json!({"definition_id": "tamma-ai.issue-to-pr", "repo_path": repo, "project_id": "shop",
               "brief": "Fix the export crash.", "test_command": ["cargo", "test"]}),
        "local:test",
    );
    let id = cloud.started.lock().unwrap()[0].workflow_id.clone();
    let status = common::status(&wf, &id);
    assert_eq!(status["status"], "waiting", "{}", status["escalation"]);
    assert_eq!(
        status["escalation"],
        json!({"flow_off": {"run": "debug", "flow_id": "adl.debug"}})
    );
    let said = h.events_of("WORKFLOW.RUN.WAITING");
    let said = said.last().unwrap();
    assert_eq!(said["gate"], "flow_off");
    assert_eq!(said["run"], "debug");
    assert_eq!(said["bookmark_id"], "adl.debug");
    // Driven again while still off: it waits, and nothing starts again.
    wf.drive(&id).unwrap();
    assert_eq!(cloud.started.lock().unwrap().len(), 1);
    assert_eq!(common::status(&wf, &id)["status"], "waiting");
    // Debugging on again: it goes on, and the hunt starts.
    *cloud.on.lock().unwrap() = true;
    wf.set_shared_flows(Default::default());
    let _ = wf.drive(&id);
    assert_eq!(cloud.started.lock().unwrap().len(), 2);
    let status = common::status(&wf, &id);
    assert!(
        status["escalation"].get("flow_off").is_none(),
        "{}",
        status["status"]
    );
    assert_eq!(
        h.events_of("WORKFLOW.RUN.RESUMED")
            .iter()
            .filter(|e| e["workflow_id"] == id.as_str())
            .map(|e| e["resumed_by"].clone())
            .collect::<Vec<_>>(),
        [json!("flow_on")]
    );
}
