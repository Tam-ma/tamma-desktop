//! No workflow starts while the agent is not ready (no account ranked for the work), whatever
//! started it: a direct start, Chat starting it on its own at a high dial, a schedule, or an
//! approval. A dry run only previews, so it still runs.
#![allow(clippy::disallowed_types)]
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
        models: Default::default(),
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

/// Each workflow needs the roles its steps can run as, and only those. Implementing work can
/// gain the design step (from the request at the start, or once an accepted plan touches the
/// interface), so it needs the UX designer too; planning and triage never do. Tamma AI
/// playbooks need the roles their steps run as on this computer.
#[test]
fn each_workflow_needs_the_roles_its_steps_can_run_as() {
    let roles = |id: &str| {
        let mut r: Vec<String> = tamma_workflows::engine::definition(id)
            .unwrap()
            .routing_roles()
            .into_iter()
            .map(str::to_owned)
            .collect();
        r.sort();
        r
    };
    let issue_to_pr = roles("adl.issue-to-pr");
    for role in [
        "ux_designer",
        "implementer",
        "debugger",
        "tester",
        "reviewer",
        "orchestrator",
    ] {
        assert!(
            issue_to_pr.iter().any(|r| r == role),
            "{role}: {issue_to_pr:?}"
        );
    }
    for id in ["adl.plan", "adl.triage"] {
        assert!(
            !roles(id).iter().any(|r| r == "ux_designer"),
            "{id}: {:?}",
            roles(id)
        );
    }
    let mut tamma_ai: Vec<String> = tamma_providers::roles::TAMMA_AI_ROUTING_ROLES
        .iter()
        .map(|r| (*r).to_owned())
        .collect();
    tamma_ai.sort();
    assert_eq!(roles("tamma-ai.issue-to-pr"), tamma_ai);
}

/// CT-3 / D15-2 (4): Local `adl.triage` runs strictly under `orchestrator`, with zero active
/// `"triager"` references in the workflow definition, routing roles, agent requests, or events.
#[test]
fn ct3_local_adl_triage_runs_strictly_under_orchestrator() {
    use tamma_workflows::engine::{definition, StageDef};

    let def = definition("adl.triage").expect("adl.triage exists");
    assert_eq!(def.routing_roles(), vec!["orchestrator"]);
    assert_eq!(def.stages.len(), 1);
    match &def.stages[0] {
        StageDef::Lifecycle { spec, .. } => {
            assert_eq!(spec.stage_id, "triage");
            assert_eq!(spec.role, "orchestrator");
            assert_ne!(spec.role, "triager");
        }
        other => panic!("expected Lifecycle triage stage, got {other:?}"),
    }

    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.triage",
                "project_id": "shop",
                "issue_id": "ISSUE-42",
                "brief": "Triage the crash",
                "wait": true
            }),
            "local:test",
        )
        .unwrap();
    assert_ended(&started);
    assert_eq!(started["stages"][0]["role"], "orchestrator");
    assert_eq!(started["stages"][0]["state"], "done");
    assert!(started["accepted"]["triage"].is_string(), "{started}");

    // Every agent call made by `adl.triage` ran strictly under `orchestrator`.
    let calls = h.agent.calls();
    assert!(!calls.is_empty());
    assert!(
        calls.iter().all(|c| c.role == "orchestrator"),
        "expected orchestrator role, got: {:?}",
        calls.iter().map(|c| &c.role).collect::<Vec<_>>()
    );

    // Zero references to `"triager"` in emitted events, and WORKFLOW.STAGE.STARTED names
    // `orchestrator` as its role.
    let recorded = h.events.lock().unwrap().clone();
    let all_json = serde_json::to_string(&recorded).unwrap();
    assert!(
        !all_json.contains("triager"),
        "events must not reference triager: {all_json}"
    );
    let stage_started = recorded
        .iter()
        .find(|e| e.event_type == "WORKFLOW.STAGE.STARTED")
        .expect("WORKFLOW.STAGE.STARTED event");
    assert_eq!(stage_started.payload["role"], "orchestrator");
}
