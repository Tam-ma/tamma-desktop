//! The plan review converges: every stage sees the person's request and their clarity-check
//! answers, the reviewer judges the plan against that scope with its earlier issues in hand,
//! and a person's "request revision" after the rounds ran out keeps the open issues.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{AgentRequest, Scripted};

const REQUEST: &str = "Add per-account rate limiting to the public API: 100 requests per minute.";

/// A run started from chat: the person's words are in `input.original_request`, no brief.
fn start_from_chat(wf: &tamma_workflows::Workflows) -> Value {
    wf.workflow_start(
        json!({"definition_id": "adl.plan", "issue_id": "ISSUE-1", "project_id": "proj",
               "input": {"original_request": REQUEST}}),
        "local:test",
    )
    .unwrap()
}

fn issue(id: &str, severity: &str, description: &str) -> Value {
    json!({"id": id, "severity": severity, "category": "correctness",
           "description": description, "proposedAction": format!("Fix {id}.")})
}

fn review(verdict: &str, issues: Vec<Value>) -> Scripted {
    Scripted::Review {
        verdict: verdict.into(),
        issues,
    }
}

fn calls_of(h: &Harness, key: K) -> Vec<AgentRequest> {
    h.agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == key)
        .collect()
}

#[test]
fn the_request_reaches_every_stage_without_a_brief() {
    let h = Harness::new();
    let wf = h.open();
    let s = start_from_chat(&wf);
    assert_eq!(s["status"], "completed", "{s}");
    let calls = h.agent.calls();
    for key in [K::Findings, K::AmbiguityAssessment, K::Plan, K::Review] {
        let call = calls
            .iter()
            .find(|c| c.document_type == key)
            .unwrap_or_else(|| panic!("no {key:?} turn"));
        assert!(
            call.render_prompt().contains(REQUEST),
            "{key:?} turn is missing the request:\n{}",
            call.render_prompt()
        );
    }
}

#[test]
fn a_brief_keeps_the_persons_own_words_too() {
    let h = Harness::new();
    let wf = h.open();
    wf.workflow_start(
        json!({"definition_id": "adl.plan", "issue_id": "ISSUE-1", "project_id": "proj",
               "brief": "Rate limiting", "input": {"original_request": REQUEST}}),
        "local:test",
    )
    .unwrap();
    let plan = &calls_of(&h, K::Plan)[0];
    assert!(
        plan.brief.contains("Issue brief: Rate limiting"),
        "{}",
        plan.brief
    );
    assert!(plan.brief.contains(REQUEST), "{}", plan.brief);
}

#[test]
fn clarification_answers_reach_the_planner_and_the_reviewer() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({"score": 0.8, "threshold": 0.5, "recommendation": "clarify", "ambiguities": [
            {"id": "a1", "kind": "requirement", "impact": "high", "description": "Is the limit per account or per key?"},
            {"id": "a2", "kind": "acceptance", "impact": "medium", "description": "What does a limited caller get back?"}]}),
    );
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "clarification");
    let r = respond(
        &wf,
        &task,
        "accept",
        json!({"answers": [
            {"questionId": "a1", "answer": "Per account."},
            {"questionId": "a2", "answer": "HTTP 429 with a Retry-After header."}]}),
    );
    assert_eq!(r["workflow"]["status"], "completed", "{r}");
    let plan = &calls_of(&h, K::Plan)[0];
    for needle in [
        "Is the limit per account or per key?",
        "Per account.",
        "HTTP 429 with a Retry-After header.",
    ] {
        assert!(
            plan.brief.contains(needle),
            "planner misses {needle:?}:\n{}",
            plan.brief
        );
    }
    let reviewer = &calls_of(&h, K::Review)[0];
    assert!(
        reviewer
            .brief
            .contains("HTTP 429 with a Retry-After header."),
        "{}",
        reviewer.brief
    );
}

#[test]
fn a_reply_in_own_words_at_the_clarity_check_reaches_the_planner_as_written() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({"score": 0.8, "threshold": 0.5, "recommendation": "clarify", "ambiguities": [
            {"id": "a1", "kind": "requirement", "impact": "high", "description": "Is the limit per account or per key?"}]}),
    );
    // The analyst's second pass takes the reply and lets planning go ahead.
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({"score": 0.1, "threshold": 0.5, "recommendation": "proceed", "ambiguities": []}),
    );
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    let reply = "Per account, and a limited caller gets HTTP 429.";
    let r = respond(&wf, &task, "request_revision", json!({"feedback": reply}));
    assert_eq!(r["workflow"]["status"], "completed", "{r}");
    let plan = &calls_of(&h, K::Plan)[0];
    assert!(plan.brief.contains(reply), "{}", plan.brief);
}

/// The benchmark pattern: each round the reviewer finds something new. Every review now
/// carries the request, the scope rules and the issues it raised before; a re-review whose
/// remaining issues are only minor approves instead of asking for yet another round.
#[test]
fn plan_review_converges_when_only_follow_ups_remain() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push(
        K::Review,
        review(
            "request_changes",
            vec![issue(
                "LIMIT_KEY",
                "blocking",
                "The plan never says what the limit is keyed on.",
            )],
        ),
    );
    h.agent.push(
        K::Review,
        review(
            "request_changes",
            vec![
                issue(
                    "LEGACY_KEYS",
                    "minor",
                    "Keys created before this change have no counter.",
                ),
                issue(
                    "LOAD_TEST",
                    "nit",
                    "Add a load test at ten times the limit.",
                ),
            ],
        ),
    );
    let s = start_from_chat(&wf);
    assert_eq!(s["status"], "completed", "{s}");

    let plans = calls_of(&h, K::Plan);
    assert_eq!(plans.len(), 2, "one revision, then approval");
    let reviews = calls_of(&h, K::Review);
    assert_eq!(reviews.len(), 2);
    // The planner gets the issue it must address and its previous plan.
    let revise = plans[1].render_prompt();
    assert!(revise.contains("LIMIT_KEY [blocking]"), "{revise}");
    assert!(revise.contains("Previous output:"), "{revise}");
    // Both reviews know what was asked and how to judge scope.
    for r in &reviews {
        let prompt = r.render_prompt();
        assert!(prompt.contains(REQUEST), "{prompt}");
        assert!(
            prompt.contains("Do not ask for work the request does not ask for."),
            "{prompt}"
        );
    }
    // The re-review checks the earlier issue first.
    let second = reviews[1].render_prompt();
    assert!(second.contains("This is a re-review."), "{second}");
    assert!(second.contains("LIMIT_KEY [blocking]"), "{second}");
    assert!(!reviews[0].render_prompt().contains("This is a re-review."));

    // The follow-ups stay on the recorded review, which now approves.
    let docs = wf
        .document_list(json!({"workflow_id": s["workflow_id"], "document_type": "review"}))
        .unwrap();
    let last = docs["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["envelope"]["body"].clone())
        .find(|b| b["issues"].as_array().is_some_and(|i| i.len() == 2))
        .expect("the second review is stored");
    assert_eq!(last["verdict"], "approve", "{last}");
}

/// Fail-closed: a major or blocking issue in every round still exhausts the rounds.
#[test]
fn blocking_issues_still_block() {
    let h = Harness::new();
    let wf = h.open();
    for n in 0..3 {
        h.agent.push(
            K::Review,
            review(
                "request_changes",
                vec![issue(
                    &format!("BUG_{n}"),
                    "major",
                    "Requests over the limit are let through.",
                )],
            ),
        );
    }
    let s = start_from_chat(&wf);
    assert_eq!(s["status"], "waiting", "{s}");
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["kind"], "escalation");
    assert_eq!(task["reason"], "RoundsExhausted");
}

/// After "Needs you", the person's "request revision" used to replace the reviewer's open
/// issues with their note ("address the open review comments") and allow one review only.
#[test]
fn revision_after_rounds_exhausted_keeps_the_open_issues_and_a_new_budget() {
    let h = Harness::new();
    let wf = h.open();
    for n in 0..3 {
        h.agent.push(
            K::Review,
            review(
                "request_changes",
                vec![issue(
                    &format!("OPEN_{n}"),
                    "blocking",
                    "The counter is never reset.",
                )],
            ),
        );
    }
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["reason"], "RoundsExhausted");

    // After the person's decision: one more round of changes, then approval.
    h.agent.push(
        K::Review,
        review(
            "request_changes",
            vec![issue(
                "AFTER",
                "blocking",
                "The reset window is not stated.",
            )],
        ),
    );
    let note = "Please address the open review comments and continue.";
    let r = respond(&wf, &task, "request_revision", json!({"feedback": note}));
    assert_eq!(r["workflow"]["status"], "completed", "{r}");
    assert_eq!(status(&wf, id)["status"], "completed");

    let plans = calls_of(&h, K::Plan);
    assert_eq!(
        plans.len(),
        5,
        "3 reviewed plans, then 2 after the person's decision"
    );
    let after_person = plans[3].render_prompt();
    assert!(after_person.contains("OPEN_2 [blocking]"), "{after_person}");
    assert!(after_person.contains(note), "{after_person}");
    let next = plans[4].render_prompt();
    assert!(next.contains("AFTER [blocking]"), "{next}");
}
