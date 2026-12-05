//! The repair turn needs the exact field to edit when a document contains duplicate IDs.
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use tamma_workflows::documents::{
    examples::valid_example, validate_body, DocumentTypeKey as K, ReferenceSets,
};

fn duplicate_fields(key: K) -> &'static [(&'static str, &'static str, &'static str)] {
    match key {
        K::Findings => &[
            ("evidence", "id", "FINDINGS.DUPLICATE_EVIDENCE_ID"),
            ("findings", "id", "FINDINGS.DUPLICATE_FINDING_ID"),
        ],
        K::AmbiguityAssessment => &[("ambiguities", "id", "AMBIGUITY.DUPLICATE_ID")],
        K::Clarification => &[("questions", "id", "CLARIFICATION.DUPLICATE_QUESTION_ID")],
        K::Decomposition => &[("tasks", "id", "DECOMPOSITION.DUPLICATE_TASK_ID")],
        K::Plan => &[("tasks", "id", "PLAN.DUPLICATE_TASK_ID")],
        K::Design => &[("alternatives", "id", "DESIGN.DUPLICATE_ALTERNATIVE_ID")],
        K::Review => &[("issues", "id", "REVIEW.DUPLICATE_ISSUE_ID")],
        K::Diagnosis => &[("hypotheses", "id", "DIAGNOSIS.DUPLICATE_HYPOTHESIS_ID")],
        K::TestSpec => &[("cases", "id", "TEST_SPEC.DUPLICATE_CASE_ID")],
        K::AcceptanceCriteria => &[("criteria", "id", "ACCEPTANCE.DUPLICATE_CRITERION_ID")],
        K::BacklogOrdering => &[("items", "id", "BACKLOG.DUPLICATE_ITEM_ID")],
        K::SprintPlan => &[("assignments", "taskId", "SPRINT.TASK_ASSIGNED_TWICE")],
        K::TestPlan => &[
            ("risks", "id", "TEST_PLAN.DUPLICATE_RISK_ID"),
            ("cases", "id", "TEST_PLAN.DUPLICATE_CASE_ID"),
        ],
        K::ThreatModel => &[
            ("assets", "id", "THREAT_MODEL.DUPLICATE_ASSET_ID"),
            ("boundaries", "id", "THREAT_MODEL.DUPLICATE_BOUNDARY_ID"),
            ("threats", "id", "THREAT_MODEL.DUPLICATE_THREAT_ID"),
        ],
        K::UxSpec => &[
            ("screens", "id", "UX_SPEC.DUPLICATE_SCREEN_ID"),
            ("flows", "id", "UX_SPEC.DUPLICATE_FLOW_ID"),
            ("checkableItems", "id", "UX_SPEC.DUPLICATE_CHECK_ID"),
        ],
        K::TriageDecision | K::Prose => &[],
    }
}

#[test]
fn each_repeated_document_identifier_points_the_repair_turn_to_the_second_occurrence() {
    for &key in K::ALL {
        for &(list, field, code) in duplicate_fields(key) {
            let mut body = valid_example(key);
            if list == "checkableItems" {
                body[list] = json!([{"id":"check-1","section":"layout","expectation":"Keep the total visible"}]);
            }
            let rows = body[list].as_array_mut().unwrap();
            let index = rows.len();
            rows.push(rows[0].clone());
            let report = validate_body(key, &body, &ReferenceSets::default());
            let pointer = format!("/{list}/{index}/{field}");
            assert!(
                report
                    .violations
                    .iter()
                    .any(|v| v.code == code && v.pointer == pointer && v.repairable),
                "{key}/{list}: {:?}",
                report.violations
            );
        }
    }
}

#[test]
fn dangling_document_references_report_the_editable_entry_and_clear_after_repair() {
    for (key, pointer, code) in [
        (
            K::BacklogOrdering,
            "/items/1/prerequisites/0",
            "BACKLOG.UNRESOLVED_PREREQUISITE",
        ),
        (
            K::ThreatModel,
            "/threats/0/boundaryRefs/0",
            "THREAT_MODEL.UNRESOLVED_BOUNDARY",
        ),
        (
            K::UxSpec,
            "/checkableItems/0/screenId",
            "UX_SPEC.UNKNOWN_SCREEN",
        ),
    ] {
        let mut body = valid_example(key);
        if key == K::UxSpec {
            body["checkableItems"] = json!([{"id":"check-1","section":"layout",
                "expectation":"Keep the total visible","screenId":body["screens"][0]["id"]}]);
        }
        let original = body.pointer(pointer).unwrap().clone();
        *body.pointer_mut(pointer).unwrap() = Value::String("missing-reference".into());
        let report = validate_body(key, &body, &ReferenceSets::default());
        assert!(
            report
                .violations
                .iter()
                .any(|v| v.pointer == pointer && v.code == code),
            "{key}: {:?}",
            report.violations
        );
        *body.pointer_mut(pointer).unwrap() = original;
        assert!(validate_body(key, &body, &ReferenceSets::default()).ok);
    }
}
