//! Every invalid catalog row gives a diagnostic that identifies the editable source field.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_workflows::governance::*;
#[test]
fn each_invalid_catalog_descriptor_names_its_field_and_the_duplicate_row() {
    let mut cat = shipped_catalog().clone();
    let orig = cat.clone();
    let template = cat.descriptors[0].clone();
    let index = cat.descriptors.len();
    let mut broken = template.clone();
    broken.key = "not an action id".into();
    broken.group = "not a group".into();
    broken.shipped_min_autonomy = ALWAYS_HUMAN + 1;
    cat.descriptors.push(broken);
    cat.descriptors.push(template);
    let errors = validate_catalog(&cat);
    for (code, pointer) in [
        ("SHAPE.INVALID_FORMAT", format!("/descriptors/{index}/key")),
        ("SHAPE.INVALID_VALUE", format!("/descriptors/{index}/group")),
        (
            "SHAPE.TOO_BIG",
            format!("/descriptors/{index}/shippedMinAutonomy"),
        ),
        (
            "CATALOG.DUPLICATE_KEY",
            format!("/descriptors/{}/key", index + 1),
        ),
    ] {
        assert!(
            errors
                .iter()
                .any(|v| v.code == code && v.pointer == pointer),
            "{errors:?}"
        );
    }
    let mut cat = orig;
    cat.descriptors.retain(|d| d.group != ACTION_GROUPS[0]);
    assert!(validate_catalog(&cat)
        .iter()
        .any(|v| v.code == "CATALOG.GROUP_EMPTY" && v.message.contains(ACTION_GROUPS[0])));
}

#[test]
fn locked_and_unclassified_actions_preserve_their_review_requirement_in_catalog_diagnostics() {
    let mut cat = shipped_catalog().clone();
    let pos = cat
        .descriptors
        .iter()
        .position(|d| d.key == MCP_TOOL_INVOKE_KEY)
        .unwrap();
    cat.descriptors[pos].shipped_min_autonomy = 1;
    let errors = validate_catalog(&cat);
    assert!(errors
        .iter()
        .any(|e| e.code == "CATALOG.MCP_NOT_ALWAYS_HUMAN"
            && e.pointer == format!("/descriptors/{pos}/shippedMinAutonomy")));
    let pos = cat
        .descriptors
        .iter()
        .position(|d| {
            shipped_matrix()
                .action_by_id(&d.key)
                .is_some_and(|a| a.locked)
        })
        .unwrap();
    cat.descriptors[pos].shipped_min_autonomy = 50;
    assert!(validate_catalog(&cat)
        .iter()
        .any(|v| v.code == "CATALOG.LOCKED_NOT_ALWAYS_HUMAN"
            && v.pointer == format!("/descriptors/{pos}/shippedMinAutonomy")));
    cat.descriptors[pos].shipped_min_autonomy = ALWAYS_HUMAN;
    cat.descriptors[pos].escalatable = false;
    assert!(validate_catalog(&cat)
        .iter()
        .any(|v| v.code == "CATALOG.ALWAYS_HUMAN_NOT_ESCALATABLE"
            && v.pointer == format!("/descriptors/{pos}/shippedMinAutonomy")));
}

mod common;

#[test]
fn a_replaced_document_override_request_changes_the_stored_policy_only_after_acceptance() {
    use serde_json::json;
    let h = common::Harness::new();
    let wf = h.open();
    let original = wf.governance_dial_get().unwrap();
    for invalid in [
        json!({}),
        json!({"value":101}),
        json!({"document_type":"unknown","value":45}),
        json!({"document_type":"plan","document_overrides":[]}),
    ] {
        assert!(wf.governance_dial_request(invalid, "cli", true).is_err());
        assert_eq!(wf.task_inbox(json!({})).unwrap()["tasks"], json!([]));
    }
    let request = |value| {
        wf.governance_dial_request(json!({"document_type":"plan","value":value}), "cli", true)
            .unwrap()
    };
    let superseded = request(65);
    let latest = request(70);
    let cancelled = wf.task_inbox(json!({"state":"cancelled"})).unwrap();
    assert_eq!(cancelled["tasks"][0]["task_id"], superseded["task_id"]);
    assert_eq!(wf.governance_dial_get().unwrap(), original);
    for (pending, expected) in [(Some(latest), 70), (None, 80)] {
        let pending = pending.unwrap_or_else(|| request(expected));
        let card = json!({"task_id":pending["task_id"],"expected_revision":pending["revision"],
            "command_id":format!("answer-{expected}"),"response":"accept"});
        wf.task_respond(card, "local-uid:fixture").unwrap();
        let stored = h.open().effective_autonomy_policy().unwrap();
        let plans: Vec<_> = stored
            .document_overrides
            .iter()
            .filter(|o| o.document_type == tamma_workflows::documents::DocumentTypeKey::Plan)
            .collect();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].autonomy, Some(expected));
        assert_eq!(json!(stored.global_dial), original["value"]);
    }
}

#[test]
fn catalog_only_actions_keep_their_declared_risk_in_the_forecast_request() {
    use tamma_workflows::decision::{planned_action_from_catalog, ActionTrait, DecisionKind};
    let mut catalog = shipped_catalog().clone();
    let mut entry = catalog.descriptors[0].clone();
    entry.key = "fixture.audit".into();
    entry.escalatable = true;
    entry.shipped_min_autonomy = 50;
    for (risk, expected) in [
        ("read-only", Some(ActionTrait::ReadOnly)),
        ("mutating", Some(ActionTrait::Mutating)),
        ("command", Some(ActionTrait::Command)),
        ("destructive", Some(ActionTrait::Destructive)),
        ("unclassified", None),
    ] {
        entry.risk = risk.to_owned();
        catalog.descriptors.push(entry.clone());
        let preview = planned_action_from_catalog(
            "next",
            DecisionKind::ToolApproval,
            &catalog,
            &AutonomyPolicy::default(),
            &entry.key,
            75,
        );
        assert_eq!(
            preview.request.abstract_view.traits,
            expected.into_iter().collect(),
            "{risk}"
        );
        catalog.descriptors.pop();
    }
}
