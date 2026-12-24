//! The repair turn needs the exact field to edit when a document contains duplicate IDs.
#![allow(clippy::disallowed_types)]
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
        K::Stories => &[
            ("stories", "id", "STORIES.DUPLICATE_STORY_ID"),
            ("stories", "slug", "STORIES.DUPLICATE_SLUG"),
        ],
        K::TriageDecision | K::Prose | K::WorkBrief | K::Epic => &[],
        K::Nfr => &[("requirements", "id", "NFR.DUPLICATE_ID")],
        K::Components => &[
            ("components", "id", "COMPONENTS.DUPLICATE_ID"),
            ("components", "slug", "COMPONENTS.DUPLICATE_SLUG"),
        ],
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

mod common;

#[test]
fn an_import_without_an_issue_keeps_its_original_id_and_gains_a_queryable_local_issue() {
    let source = common::Harness::new();
    let minted = source
        .open()
        .document_register(json!({
            "document_type":"plan","body":valid_example(K::Plan)
        }))
        .unwrap();
    let mut envelope = minted["document"]["envelope"].clone();
    envelope.as_object_mut().unwrap().remove("issueId");
    let dest = common::Harness::new();
    let wf = dest.open();
    let request = json!({"envelope":envelope});
    let first = wf.document_register(request.clone()).unwrap();
    let stored = &first["document"];
    let issue_id = stored["issue_id"].as_str().unwrap();
    assert!(issue_id.starts_with("local-"));
    assert_eq!(stored["import_source_id"], envelope["documentId"]);
    let reopened = dest.open();
    let replay = reopened.document_register(request).unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["document"], *stored);
    assert_eq!(
        reopened
            .document_list(json!({"issue_id":issue_id}))
            .unwrap()["documents"],
        json!([stored])
    );
    assert!(reopened
        .document_list(json!({"state":"unrecognized"}))
        .unwrap_err()
        .message
        .contains("unknown state"));

    let db = rusqlite::Connection::open(dest.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE documents SET state='retired-state' WHERE document_id=?1",
        [envelope["documentId"].as_str().unwrap()],
    )
    .unwrap();
    let error = reopened
        .document_get(json!({"document_id":envelope["documentId"]}))
        .unwrap_err();
    assert_eq!(error.code, tamma_core::ErrorCode::Internal);
    assert!(error.message.contains("corrupt document state"));
}
