//! Status and recovery read reviews written before all operation metadata was available.
#![allow(clippy::unwrap_used)]
mod common;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;

#[test]
fn old_reviews_keep_their_subject_and_settler_after_the_producer_journal_is_lost() {
    let h = common::Harness::new();
    let wf = h.open();
    h.agent.push_body(K::Plan,json!({"summary":"Export invoices.","tasks":[{"id":"step-export","title":"Write invoice export","files":["invoices.rs"],"testIntent":"Check the export","dependsOn":[]}]}));
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Export the invoices."}),
            "local:test",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let existing = common::status(&wf, id);
    let plan = existing["review_history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "plan")
        .unwrap();
    let review = plan["document_id"].as_str().unwrap();
    let subject = plan["subject_id"].as_str().unwrap();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let lineage: String = db
        .query_row(
            "SELECT lineage_id FROM documents WHERE document_id=?1",
            [subject],
            |r| r.get(0),
        )
        .unwrap();
    db.execute(
        "DELETE FROM lifecycle_ops WHERE document_id IN (?1,?2) AND kind='produce'",
        params![subject, review],
    )
    .unwrap();
    db.execute("UPDATE workflows SET outputs=json_set(outputs,'$.plan.settled_reviews',json(?2)) WHERE workflow_id=?1",params![id,json!({review:{"decided_by":"billing-owner","reason":"Reviewed exported totals"}}).to_string()]).unwrap();
    // Old journals sometimes retain structured summaries from their original producer.
    let old_summary = json!({"text":"Verified the old invoice format"});
    db.execute("UPDATE lifecycle_ops SET output=json_set(output,'$.body.summary',json(?2)) WHERE kind='review' AND json_extract(output,'$.body.subject.id')=?1",params![subject,old_summary.to_string()]).unwrap();
    let read = || -> Value {
        common::status(&h.open(), id)["review_history"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["document_id"] == review)
            .unwrap()
            .clone()
    };
    db.execute(
        "UPDATE documents SET envelope=json_set(envelope,'$.body.summary',?2) WHERE document_id=?1",
        params![review, "step-export.txt dependsOn: 'billing'"],
    )
    .unwrap();
    let plan = read();
    assert_eq!(plan["stage"], lineage);
    assert_eq!(plan["generation"], Value::Null);
    assert_eq!(plan["summary"], "step-export.txt depends on 'billing'");
    assert_eq!(plan["reviewers"][0]["summary"], old_summary);
    assert_eq!(plan["settled_by"], "billing-owner");
    assert_eq!(plan["settled_reason"], "Reviewed exported totals");
    db.execute("UPDATE documents SET envelope=json_set(envelope,'$.body.subject',json(?2),'$.body.summary',json(?3)) WHERE document_id=?1",params![review,json!({"kind":"diff","id":"sealed-change"}).to_string(),old_summary.to_string()]).unwrap();
    let diff = read();
    assert_eq!(diff["kind"], "diff");
    assert_eq!(diff["stage"], "diff_review");
    assert_eq!(diff["subject_id"], "sealed-change");
    assert_eq!(diff["summary"], old_summary);
}

#[test]
fn a_restored_rejected_plan_keeps_its_reason_without_publishing_an_accepted_document() {
    for reason in [None, Some("Use the billing requirements instead")] {
        let h = common::Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":40}), "local:test")
            .unwrap();
        let start = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","brief":"Plan an export."}),
                "local:test",
            )
            .unwrap();
        let id = start["workflow_id"].as_str().unwrap();
        assert_eq!(
            common::pending_task(&wf, id)["action_key"],
            "document-type:plan"
        );
        let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute("UPDATE lifecycle_runs SET phase='rejected',context=?2 WHERE workflow_id=?1 AND stage_id='plan'",params![id,json!({"reject_reason":reason}).to_string()]).unwrap();
        let wf = h.open();
        assert_eq!(wf.drive(id).unwrap(), "rejected");
        let saved = common::status(&wf, id);
        assert_eq!(saved["escalation"]["reason"], reason.unwrap_or("rejected"));
        assert_eq!(saved["escalation"]["stage_id"], "plan");
        assert!(saved["accepted"].get("plan").is_none());
    }
}

#[test]
fn accepting_a_card_with_a_missing_document_records_the_failure_before_the_next_stage() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":40}), "local:test")
        .unwrap();
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Plan an export."}),
            "local:test",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let task = common::pending_task(&wf, id);
    assert_eq!(task["action_key"], "document-type:plan");
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("UPDATE lifecycle_runs SET current_document_id=NULL WHERE workflow_id=?1 AND stage_id='plan'",[id]).unwrap();
    common::respond(&wf, &task, "accept", json!({}));
    let wf = h.open();
    assert_eq!(wf.drive(id).unwrap(), "failed");
    let saved = common::status(&wf, id);
    assert_eq!(
        saved["escalation"]["message"],
        "accepted run without document"
    );
    assert_eq!(saved["escalation"]["stage_id"], "plan");
    assert!(saved["accepted"].get("plan").is_none());
    assert_eq!(saved["completion_check"]["verdict"], "not_finished");
}
