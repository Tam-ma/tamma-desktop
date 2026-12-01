//! No workflow starts while the agent is not ready (no account ranked for the work), whatever
//! started it: a direct start, Chat starting it on its own at a high dial, a schedule, or an
//! approval. A dry run only previews, so it still runs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{json, Value};
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::WorkflowError;

fn needs_ranking() -> WorkflowError {
    WorkflowError::coded(
        tamma_core::ErrorCode::Conflict,
        "ROLES.NEEDS_RANKING",
        "Choose which accounts do each kind of work first.",
    )
}

fn workflows(wf: &tamma_workflows::Workflows) -> Vec<Value> {
    wf.workflow_list(json!({})).unwrap()["workflows"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn nothing_starts_without_a_ranking_whatever_starts_it() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.set_not_ready(Some(needs_ranking()));

    // A direct start.
    let err = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "issue_id": "I-1", "project_id": "proj"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("ROLES.NEEDS_RANKING"));

    // Chat starting work on its own (workflow control is automated at the shipped dial).
    h.chat.push(ChatReply {
        text: "Starting a triage.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "issue_id": "I-2"}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 3,
    });
    let chat = wf
        .orc_chat(
            json!({"text": "Triage I-2", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(chat["tool_results"][0]["status"], "failed", "{chat}");

    // A schedule run now.
    wf.schedule_create(
        json!({"schedule_id": "nightly", "project_id": "proj", "definition_id": "adl.triage",
               "trigger": {"kind": "cron", "expr": "*/5 * * * *"}, "input": {"brief": "Triage."}}),
        "local:test",
    )
    .unwrap();
    let _ = wf.schedule_run_now(
        json!({"schedule_id": "nightly", "command_id": "now-1"}),
        "local:test",
    );
    assert!(
        workflows(&wf).is_empty(),
        "nothing started: {:?}",
        workflows(&wf)
    );

    // A dry run previews without starting anything, so it never asks.
    let dry = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "issue_id": "I-3", "project_id": "proj", "dry_run": true}),
            "local:test",
        )
        .unwrap();
    assert_ne!(dry["status"], Value::Null);

    // Once the work is ranked, the same start runs.
    h.agent.set_not_ready(None);
    wf.workflow_start(
        json!({"definition_id": "adl.triage", "issue_id": "I-4", "project_id": "proj"}),
        "local:test",
    )
    .unwrap();
}
