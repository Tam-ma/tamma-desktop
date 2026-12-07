//! Check the persisted answer that lifecycle reads after task.respond commits.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{pending_task, Harness};
use serde_json::json;
use tamma_workflows::tasks::TaskResponse;

#[test]
fn every_response_to_plan_acceptance_is_visible_after_reopening_the_store() {
    use TaskResponse::*;
    for reply in [Accept, RequestRevision, Reject, Escalate, Retry] {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":40}), "local:test")
            .unwrap();
        let run = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","project_id":"test","issue_id":"ISSUE-1"}),
                "local:test",
            )
            .unwrap();
        let id = run["workflow_id"].as_str().unwrap();
        let task = pending_task(&wf, id);
        assert_eq!(task["action_key"], "document-type:plan");
        let request = json!({
            "task_id": task["task_id"], "expected_revision": task["revision"], "response": reply,
            "command_id": "answer-one", "feedback": "Correct the acceptance criteria."
        });
        let result = wf.task_respond(request.clone(), "local:test");
        drop(wf);
        let reopened = h.open();
        let bookmarks = reopened
            .workflow_bookmarks(json!({"workflow_id":id}))
            .unwrap();
        let mark = bookmarks["bookmarks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["bookmark_id"] == task["bookmark_id"])
            .unwrap();
        match reply {
            Retry => {
                assert_eq!(
                    result.unwrap_err().code,
                    tamma_core::ErrorCode::InvalidParams
                );
                assert!(mark["closed_at"].is_null());
                assert_eq!(pending_task(&reopened, id)["revision"], task["revision"]);
            }
            Accept | RequestRevision | Reject | Escalate => {
                result.unwrap();
                assert!(mark["closed_at"].is_string());
                assert_eq!(mark["response"]["decision"], reply.as_str());
                assert_eq!(mark["consumed_by"], "local:test");
                if reply == RequestRevision {
                    assert_eq!(mark["response"]["feedback"], request["feedback"]);
                }
                let again = reopened.task_respond(request, "local:test").unwrap();
                assert_eq!(
                    again["task"]["revision"].as_u64(),
                    task["revision"].as_u64().map(|r| r + 1)
                );
                if reply == Escalate {
                    assert_eq!(
                        pending_task(&reopened, id)["subject"]["escalated_from"],
                        task["task_id"]
                    );
                }
            }
        }
    }
}
