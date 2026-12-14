//! A diff review that miscopies its worktree id (right kind, exact head revision) is accepted
//! with the id corrected and the correction recorded; a document review naming another id is
//! still sent back.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{AgentRequest, ImplementPhase};

fn review_turns(h: &Harness, stage: &str) -> Vec<AgentRequest> {
    h.agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Review && c.stage_id.as_deref() == Some(stage))
        .collect()
}

fn mismatch_repairs(h: &Harness) -> usize {
    h.events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED")
        .iter()
        .filter(|e| {
            e["violation_codes"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c == "REVIEW.SUBJECT_MISMATCH"))
        })
        .count()
}

#[test]
fn a_diff_review_with_a_miscopied_worktree_id_is_accepted_and_the_correction_recorded() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    h.agent.miscopy_next_subject_id("diff", "wt-miscopied");
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-42",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "test_command": ["cargo", "test"],
            "brief": "Add a greeting module.",
            "title": "Add greeting",
        }),
        "local:test",
    )
    .unwrap();

    let turns = review_turns(&h, "diff_review");
    assert!(!turns.is_empty(), "no diff review turn");
    let subject = turns[0].subject.clone().expect("diff review subject");
    assert_eq!(subject.kind, "diff");
    assert_ne!(subject.id, "wt-miscopied");
    // Accepted on its first turn: no repair turn was asked for over the id.
    assert!(
        turns.iter().all(|t| t.violations.is_empty()),
        "the diff review was sent back"
    );
    assert_eq!(mismatch_repairs(&h), 0);
    let corrected = h.events_of("WORKFLOW.LIFECYCLE.SUBJECT_ID_CORRECTED");
    assert_eq!(corrected.len(), 1, "{corrected:?}");
    assert_eq!(corrected[0]["named_id"], "wt-miscopied");
    assert_eq!(corrected[0]["subject"], subject.key());
}

#[test]
fn a_document_review_naming_another_id_is_still_sent_back() {
    let h = Harness::new();
    let wf = h.open();
    h.agent
        .miscopy_next_subject_id("document", "another-document");
    wf.workflow_start(
        json!({"definition_id": "adl.plan", "issue_id": "ISSUE-1", "project_id": "proj",
               "input": {"original_request": "Add per-account rate limiting."}}),
        "local:test",
    )
    .unwrap();

    let turns: Vec<AgentRequest> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Review)
        .collect();
    assert!(
        turns
            .first()
            .and_then(|t| t.subject.as_ref())
            .is_some_and(|s| s.kind == "document"),
        "the first review is not of a document"
    );
    // The plan review (a review round) checks its own subject: the turn naming another
    // document is sent back and asked again, never re-bound to the plan.
    assert_eq!(turns.len(), 2, "the review was not asked again");
    assert!(turns[0].violations.is_empty());
    assert!(
        turns[1].violations.iter().any(|v| v
            .message
            .contains(&turns[1].subject.as_ref().unwrap().id)
            || v.code == "REVIEW.SUBJECT_MISMATCH"),
        "{:?}",
        turns[1].violations
    );
    assert!(h
        .events_of("WORKFLOW.LIFECYCLE.SUBJECT_ID_CORRECTED")
        .is_empty());
}
