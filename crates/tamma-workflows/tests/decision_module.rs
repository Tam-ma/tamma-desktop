//! Integration tests verifying `route_acceptance` runs through the shared
//! [`tamma_workflows::decision::DecisionModule`], emits `DECISION.AUDIT.MADE`
//! with abstract-only fields, and preserves today's exact acceptance behaviour.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, Harness};
use serde_json::json;
use tamma_workflows::decision::{DECISION_MADE_EVENT_TYPE, DECISION_MADE_KIND};

#[test]
fn route_acceptance_emits_abstract_decision_audit_and_preserves_behaviour() {
    const BRIEF_CANARY: &str = "CANARY_BRIEF_SECRET_DO_NOT_AUDIT";
    let h = Harness::new();
    let wf = h.open();

    // Default dial is 75:
    // - Findings (level 75) <= 75 -> self-accepts (automated)
    // - AmbiguityAssessment (level 75) <= 75 -> self-accepts (automated)
    // - Plan (level 80) > 75 -> escalates to human task
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-42",
                "project_id": "proj-decision",
                "brief": format!("Implement feature with secret {BRIEF_CANARY}"),
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    let workflow_id = started["workflow_id"].as_str().unwrap();

    // Verify existing human task behavior is unchanged.
    let task = pending_task(&wf, workflow_id);
    assert_eq!(task["kind"], "acceptance");
    assert_eq!(task["action_key"], "document-type:plan");
    assert_eq!(task["reason"], "below autonomy threshold");

    // Inspect emitted DECISION.AUDIT.MADE events.
    let audits = h.events_of(DECISION_MADE_EVENT_TYPE);
    assert!(
        audits.len() >= 3,
        "expected audit events for findings, ambiguity, and plan: {audits:?}"
    );

    let findings_audit = audits
        .iter()
        .find(|e| e["actionId"] == "document-type:findings")
        .expect("findings decision audit");
    assert_eq!(findings_audit["kind"], DECISION_MADE_KIND);
    assert_eq!(findings_audit["projectId"], "proj-decision");
    assert_eq!(findings_audit["runId"], workflow_id);
    assert_eq!(findings_audit["decisionKind"], "review_acceptance");
    assert_eq!(findings_audit["actionLabel"], "Accept a Findings document.");
    assert_eq!(findings_audit["level"], 75);
    assert_eq!(findings_audit["dial"], 75);
    assert_eq!(findings_audit["escalate"], false);
    assert_eq!(findings_audit["choice"], "accept");
    assert_eq!(findings_audit["decider"], "rules");

    let plan_audit = audits
        .iter()
        .find(|e| e["actionId"] == "document-type:plan")
        .expect("plan decision audit");
    assert_eq!(plan_audit["kind"], DECISION_MADE_KIND);
    assert_eq!(plan_audit["projectId"], "proj-decision");
    assert_eq!(plan_audit["runId"], workflow_id);
    assert_eq!(plan_audit["decisionKind"], "plan_acceptance");
    assert_eq!(plan_audit["actionLabel"], "Accept a Plan document.");
    assert_eq!(plan_audit["level"], 80);
    assert_eq!(plan_audit["dial"], 75);
    assert_eq!(plan_audit["escalate"], true);
    assert!(
        plan_audit.get("choice").is_none(),
        "escalated audit event must omit null choice: {plan_audit}"
    );
    assert_eq!(plan_audit["decider"], "rules");

    // Concrete brief text must never appear in any decision audit event.
    for a in &audits {
        let raw = serde_json::to_string(a).unwrap();
        assert!(
            !raw.contains(BRIEF_CANARY),
            "concrete brief leaked into decision audit: {raw}"
        );
    }

    // Human resolution still completes the workflow identically.
    let done = respond(&wf, &task, "accept", json!({}));
    assert_eq!(done["workflow"]["status"], "completed", "{done}");
}

#[test]
fn route_acceptance_honours_human_acceptor_override_via_decision_module() {
    let h = Harness::new();
    let wf = h.open();
    // Raise dial to 100, but require Human acceptor on Plan.
    wf.governance_dial_set(
        json!({
            "value": 100,
            "document_overrides": [
                {"documentType": "plan", "acceptor": "human"}
            ]
        }),
        "local:test",
    )
    .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-43",
                "project_id": "proj-override",
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "waiting", "{started}");

    let audits = h.events_of(DECISION_MADE_EVENT_TYPE);
    let plan_audit = audits
        .iter()
        .find(|e| e["actionId"] == "document-type:plan")
        .expect("plan decision audit");
    assert_eq!(plan_audit["dial"], 100);
    assert_eq!(plan_audit["level"], 80);
    assert_eq!(plan_audit["escalate"], true);
    assert_eq!(plan_audit["decider"], "rules");
}
