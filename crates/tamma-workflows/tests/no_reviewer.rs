//! Dry-run finding on v0.1.10: with no independent reviewer account, work failed at plan
//! review after five AI turns without asking. It must ask the user instead ("Needs you"):
//! review it yourself, add another account, or cancel — and, where possible, ask before any
//! turn is spent.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{PortError, Scripted};

fn start(wf: &tamma_workflows::Workflows) -> Value {
    wf.workflow_start(
        json!({"definition_id": "adl.plan", "issue_id": "ISSUE-R", "project_id": "proj", "brief": "Add rate limiting."}),
        "local:test",
    )
    .unwrap()
}

fn no_second_account() -> Scripted {
    Scripted::Fail(PortError {
        reason: Some("workflow.review.no_second_account".into()),
        message: "no second reviewer available".into(),
        retryable: false,
        outcome_unknown: false,
    })
}

fn assert_reviewer_card(h: &Harness, task: &Value) {
    assert_eq!(task["kind"], "reviewer", "{task}");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("No independent reviewer is available."),
        "{summary}"
    );
    let published = h.events_of("LAWH.DECISION.PUBLISHED");
    let card = published
        .iter()
        .find(|d| d["decisionId"] == task["task_id"])
        .expect("decision card published");
    let options: Vec<(&str, &str)> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["id"].as_str().unwrap(), o["label"].as_str().unwrap()))
        .collect();
    assert_eq!(
        options,
        [
            ("accept", "Review it myself"),
            ("add_account", "Add an account"),
            ("retry", "Try again"),
            ("reject", "Cancel"),
        ]
    );
    let text = format!("{} {}", task["title"], task["summary"]).to_lowercase();
    assert!(
        !text.contains("orchestrator") && !text.contains("orc "),
        "{text}"
    );
}

#[test]
fn missing_reviewer_at_review_time_asks_instead_of_failing() {
    let h = Harness::new();
    let wf = h.open();
    // At full autonomy the plan would normally be accepted without asking.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push(K::Review, no_second_account());
    let s = start(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    assert_eq!(s["status"], "waiting", "{s}");
    let task = pending_task(&wf, id);
    assert_reviewer_card(&h, &task);

    // "Review it myself": the user's accept/reject is the review verdict.
    let r = respond(&wf, &task, "accept", json!({}));
    assert_eq!(r["workflow"]["status"], "waiting", "{r}");
    let review = pending_task(&wf, id);
    assert_eq!(review["kind"], "acceptance", "{review}");
    assert_eq!(review["action_key"], "document-type:plan");
    assert_eq!(review["subject"]["user_review"], true, "{review}");
    let done = respond(&wf, &review, "accept", json!({}));
    assert_eq!(done["workflow"]["status"], "not_finished", "{done}");
    let reviews = h
        .agent
        .calls()
        .iter()
        .filter(|c| c.document_type == K::Review)
        .count();
    assert_eq!(reviews, 1, "no further AI review after the user took over");
}

#[test]
fn missing_reviewer_is_detected_before_any_turn() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.set_reviewer_available(Some(false));
    let s = start(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    assert_eq!(s["status"], "waiting", "{s}");
    assert_reviewer_card(&h, &pending_task(&wf, id));
    assert!(h.agent.calls().is_empty(), "{:?}", h.agent.calls());

    // The user adds an account, then tries again: the normal AI review runs.
    h.agent.set_reviewer_available(Some(true));
    let task = pending_task(&wf, id);
    let r = respond(&wf, &task, "retry", json!({}));
    assert_eq!(r["workflow"]["status"], "waiting", "{r}");
    let accept = pending_task(&wf, id);
    assert_eq!(accept["kind"], "acceptance");
    assert!(accept["subject"].get("user_review").is_none(), "{accept}");
    assert!(h.agent.calls().iter().any(|c| c.document_type == K::Review));
}

#[test]
fn trying_again_without_a_new_account_asks_again() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.set_reviewer_available(Some(false));
    let s = start(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let first = pending_task(&wf, id);
    let r = respond(&wf, &first, "retry", json!({}));
    assert_eq!(r["workflow"]["status"], "waiting", "{r}");
    // The same card stays open (no new card per click).
    let second = pending_task(&wf, id);
    assert_eq!(second["kind"], "reviewer");
    assert_eq!(second["task_id"], first["task_id"]);
    assert_eq!(second["state"], "pending");
    let inbox = wf.task_inbox(json!({"workflow_id": id})).unwrap();
    assert_eq!(inbox["tasks"].as_array().unwrap().len(), 1, "{inbox}");
    // Clicking again still works on the same card.
    let r = respond(
        &wf,
        &second,
        "retry",
        json!({"command_id": "cmd-retry-again"}),
    );
    assert_eq!(r["workflow"]["status"], "waiting", "{r}");
    assert_eq!(pending_task(&wf, id)["task_id"], first["task_id"]);
    assert!(h.agent.calls().is_empty());
}

#[test]
fn cancel_stops_the_work() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.set_reviewer_available(Some(false));
    let s = start(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    let r = respond(&wf, &task, "reject", json!({}));
    assert_eq!(r["workflow"]["status"], "cancelled", "{r}");
    assert_eq!(status(&wf, id)["status"], "cancelled");
    assert!(h.agent.calls().is_empty());
}

#[test]
fn reviewing_yourself_covers_the_code_review_too() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.set_reviewer_available(Some(false));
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
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "reviewer");
    respond(&wf, &task, "accept", json!({}));
    let plan = pending_task(&wf, id);
    assert_eq!(plan["action_key"], "document-type:plan", "{plan}");
    respond(&wf, &plan, "accept", json!({}));
    // The code review is the user's too: no AI review turn, and their reject stops the work.
    let code = pending_task(&wf, id);
    assert_eq!(code["kind"], "acceptance", "{code}");
    assert_eq!(code["subject"]["user_review"], true, "{code}");
    let r = respond(
        &wf,
        &code,
        "reject",
        json!({"reason": "Not the change I asked for."}),
    );
    assert_eq!(r["workflow"]["status"], "rejected", "{r}");
    assert!(!h.agent.calls().iter().any(|c| c.document_type == K::Review));
    assert!(h.forge.performed().is_empty());
}

#[test]
fn asking_for_code_changes_as_the_reviewer_runs_another_fix() {
    use tamma_workflows::ports::ImplementPhase;
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.set_reviewer_available(Some(false));
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-43", "project_id": "proj",
                "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                "brief": "Add a greeting module.", "title": "Add greeting",
            }),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap();
    respond(&wf, &pending_task(&wf, id), "accept", json!({}));
    respond(&wf, &pending_task(&wf, id), "accept", json!({}));
    let code = pending_task(&wf, id);
    assert_eq!(code["subject"]["user_review"], true, "{code}");
    let fixes = |h: &Harness| {
        h.implementer
            .calls()
            .iter()
            .filter(|r| r.phase == ImplementPhase::Fix)
            .count()
    };
    let before = fixes(&h);
    respond(
        &wf,
        &code,
        "request_revision",
        json!({"feedback": "Use a constant for the greeting."}),
    );
    assert_eq!(fixes(&h), before + 1, "the change goes back for a fix");
    let again = pending_task(&wf, id);
    assert_eq!(again["subject"]["user_review"], true, "{again}");
    assert_ne!(again["task_id"], code["task_id"]);
    let done = respond(&wf, &again, "accept", json!({}));
    assert_ne!(done["workflow"]["status"], "failed", "{done}");
    assert_ne!(done["workflow"]["status"], "rejected", "{done}");
    assert!(!h.agent.calls().iter().any(|c| c.document_type == K::Review));
}
