//! A review must work with a single provider: the reviewer is another provider, else another
//! model, else the same model in a fresh session (chosen by the provider hub). The run never
//! stops to ask "Who should review this work?" (#119's question is gone) and records which
//! case it used.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;

fn start(wf: &tamma_workflows::Workflows) -> Value {
    wf.workflow_start(
        json!({"definition_id": "adl.plan", "issue_id": "ISSUE-R", "project_id": "proj", "brief": "Add rate limiting."}),
        "local:test",
    )
    .unwrap()
}

#[test]
fn a_plan_review_never_asks_who_should_review() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.set_reviewer_independence(Some("fresh_session"));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let s = start(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    assert_ne!(s["status"], "failed", "{s}");
    let inbox = wf
        .task_inbox(json!({"workflow_id": id, "state": "all"}))
        .unwrap();
    assert!(
        inbox["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["kind"] != "reviewer"),
        "{inbox}"
    );

    // The reviewer is told who wrote the plan and with which model.
    let review = h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.document_type == K::Review)
        .expect("an AI review ran");
    assert_eq!(review.review_authors, ["scripted"]);
    assert_eq!(review.review_author_models, ["scripted-model"]);

    // Run history: the review records which case was used, with the reviewer's model.
    let recorded = h.events_of("DOCUMENT.REVIEW.RECORDED");
    let last = recorded.last().expect("review recorded");
    assert_eq!(last["reviewer_independence"], "fresh_session", "{last}");
    // No route said whether its model is one Tamma suggests: nothing is claimed either way.
    assert!(last.get("reviewer_model_listed").is_none(), "{last}");
    assert_eq!(last["reviewer_routes"][0]["role"], "reviewer");
    assert_eq!(last["reviewer_routes"][0]["model"], "scripted-model");
    assert_eq!(
        last["reviewer_routes"][0]["reviewer_independence"],
        "fresh_session"
    );
}

#[test]
fn the_code_review_knows_the_authors_and_their_models() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.agent.set_reviewer_independence(Some("cross_model"));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-42", "project_id": "proj",
                "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                "brief": "Add a greeting module.", "title": "Add greeting",
            }),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap();
    // Whatever gates remain are ordinary acceptance questions, never a reviewer question.
    for _ in 0..4 {
        let inbox = wf.task_inbox(json!({"workflow_id": id})).unwrap();
        let Some(task) = inbox["tasks"].as_array().unwrap().first().cloned() else {
            break;
        };
        assert_ne!(task["kind"], "reviewer", "{task}");
        if task["kind"] == "escalation" {
            // The run is held as not done; nothing more to accept.
            break;
        }
        respond(&wf, &pending_task(&wf, id), "accept", json!({}));
    }
    let code_review = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Review)
        .find(|c| c.review_authors.iter().any(|a| a == "scripted-implementer"))
        .expect("the code review names the implementer as the author");
    assert_eq!(
        code_review.review_authors.len(),
        code_review.review_author_models.len(),
        "{code_review:?}"
    );
}

/// A review that could only run on a model Tamma does not suggest (v0.1.42 benchmark: a 7B
/// local model) says so where the person sees the review, and in run history.
#[test]
fn a_review_on_a_model_tamma_does_not_suggest_says_so() {
    let h = Harness::new();
    let wf = h.open();
    h.agent
        .set_route(K::Review, "opencode", "ollama/qwen2.5:7b");
    h.agent.set_reviewer_independence(Some("cross_provider"));
    h.agent.set_reviewer_model_listed(Some(false));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let s = start(&wf);
    assert_ne!(s["status"], "failed", "{s}");

    let recorded = h.events_of("DOCUMENT.REVIEW.RECORDED");
    let last = recorded.last().expect("review recorded");
    assert_eq!(last["reviewer_routes"][0]["reviewer_model_listed"], false);
    assert_eq!(last["reviewer_model_listed"], false, "{last}");
    let titles: Vec<String> = h
        .events_of("SUBTHREAD.STATUS.CHANGED")
        .iter()
        .filter(|e| e["agent"] == "reviewer" && e["status"] == "done")
        .filter_map(|e| e["title"].as_str().map(str::to_owned))
        .collect();
    assert!(
        titles
            .iter()
            .any(|t| t.contains("ollama/qwen2.5:7b") && t.contains("not a model Tamma suggests")),
        "{titles:?}"
    );
}
