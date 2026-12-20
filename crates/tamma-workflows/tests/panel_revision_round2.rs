//! A stored two-reviewer plan must keep each reviewer's findings distinct across revisions.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use tamma_workflows::{documents::DocumentTypeKey as K, engine::StageDef, ports::Scripted};

#[test]
fn reviewers_can_reuse_an_issue_id_and_each_reads_its_own_finding_in_the_next_round() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let run = wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Plan invoice exports","wait":false}),"local:test").unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut graph = tamma_workflows::engine::definition("adl.plan")
        .unwrap()
        .stages;
    for stage in &mut graph {
        if let StageDef::Lifecycle { spec, .. } = stage {
            if spec.document_type == K::Plan {
                spec.reviewers = 2;
            }
        }
    }
    db.execute(
        "UPDATE workflows SET graph=?2 WHERE workflow_id=?1",
        rusqlite::params![id, serde_json::to_string(&graph).unwrap()],
    )
    .unwrap();
    for description in ["Missing invoice date", "Missing customer name"] {
        h.agent.push(K::Review, Scripted::Review {verdict:"request_changes".into(),
            issues:vec![json!({"id":"ISSUE","severity":"blocking","category":"correctness","description":description,"proposedAction":description})]});
    }
    wf.drive(id).unwrap();
    let run = common::status(&h.open(), id);
    assert!(run["accepted"]["plan"].is_string(), "{run}");
    let calls = h.agent.calls();
    let revision = calls
        .iter()
        .find(|c| c.document_type == K::Plan && !c.review_notes.is_empty())
        .unwrap();
    for (prefix, finding) in [
        ("r1-ISSUE", "Missing invoice date"),
        ("r2-ISSUE", "Missing customer name"),
    ] {
        assert!(revision
            .review_notes
            .iter()
            .any(|n| n.contains(prefix) && n.contains(finding)));
    }
    for (role, own, other) in [
        (
            "reviewer-1",
            "Missing invoice date",
            "Missing customer name",
        ),
        (
            "reviewer-2",
            "Missing customer name",
            "Missing invoice date",
        ),
    ] {
        let reviewer = calls.iter().rfind(|c| c.role == role).unwrap();
        let (_, history) = reviewer.brief.rsplit_once("ISSUE [blocking]").unwrap();
        assert!(history.contains(own), "{role}: {history}");
        assert!(!history.contains(other));
    }
}

/// A two-reviewer panel where one reviewer's check compared reported models and the other's
/// resolved ones records a mixed basis, and keeps each reviewer's own basis on its route.
#[test]
fn a_panel_whose_reviewers_used_different_kinds_records_a_mixed_basis() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    h.agent.set_reviewer_independence(Some("cross_model"));
    h.agent.push_review_check("reported", false);
    h.agent.push_review_check("resolved", false);
    let run = wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Plan invoice exports","wait":false}),"local:test").unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut graph = tamma_workflows::engine::definition("adl.plan")
        .unwrap()
        .stages;
    for stage in &mut graph {
        if let StageDef::Lifecycle { spec, .. } = stage {
            if spec.document_type == K::Plan {
                spec.reviewers = 2;
            }
        }
    }
    db.execute(
        "UPDATE workflows SET graph=?2 WHERE workflow_id=?1",
        rusqlite::params![id, serde_json::to_string(&graph).unwrap()],
    )
    .unwrap();
    wf.drive(id).unwrap();
    let review = h
        .events_of("DOCUMENT.REVIEW.RECORDED")
        .into_iter()
        .find(|e| e["reviewers"] == 2)
        .expect("the panel review was recorded");
    let bases: Vec<_> = review["reviewer_routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reviewer_independence_basis"].clone())
        .collect();
    assert_eq!(bases, [json!("reported"), json!("resolved")], "{review}");
    assert_eq!(review["reviewer_independence_basis"], "mixed", "{review}");
    // Panel routes record canonical role `reviewer` and keep panel slots in `slot`.
    let routes = review["reviewer_routes"].as_array().unwrap();
    assert_eq!(routes.len(), 2, "{review}");
    assert_eq!(routes[0]["role"], "reviewer", "{review}");
    assert_eq!(routes[0]["slot"], "reviewer-1", "{review}");
    assert_eq!(routes[1]["role"], "reviewer", "{review}");
    assert_eq!(routes[1]["slot"], "reviewer-2", "{review}");

    // Review panel sub-thread status events also carry canonical `agent: "reviewer"` and `slot`.
    let panel_statuses: Vec<_> = h
        .events_of("SUBTHREAD.STATUS.CHANGED")
        .into_iter()
        .filter(|e| {
            e["subThreadId"]
                .as_str()
                .is_some_and(|s| s.contains(":review:"))
        })
        .collect();
    assert!(!panel_statuses.is_empty(), "expected review status events");
    assert!(
        panel_statuses.iter().all(|e| e["agent"] == "reviewer"),
        "panel status events must record canonical reviewer role: {panel_statuses:#?}"
    );
    assert!(
        panel_statuses.iter().any(|e| e["slot"] == "reviewer-1")
            && panel_statuses.iter().any(|e| e["slot"] == "reviewer-2"),
        "panel status events must preserve slot names separately: {panel_statuses:#?}"
    );
}
