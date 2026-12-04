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
    common::assert_ended(&s);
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
        plan.brief
            .contains("Issue brief:\n<tamma-request untrusted=\"true\">\nRate limiting\n"),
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
    common::assert_ended(&status(&wf, r["workflow"]["workflow_id"].as_str().unwrap()));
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
    common::assert_ended(&status(&wf, r["workflow"]["workflow_id"].as_str().unwrap()));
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
    common::assert_ended(&s);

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
    common::assert_ended(&status(&wf, r["workflow"]["workflow_id"].as_str().unwrap()));
    common::assert_ended(&status(&wf, id));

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

/// A planner that leaves a review issue unanswered gets a repair round naming it.
#[test]
fn a_plan_revision_must_answer_each_blocking_issue() {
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
    let mut silent = tamma_workflows::documents::examples::valid_example(K::Plan);
    silent.as_object_mut().unwrap().remove("addressedComments");
    h.agent.push_body(
        K::Plan,
        tamma_workflows::documents::examples::valid_example(K::Plan),
    );
    h.agent.push_body(K::Plan, silent);
    let s = start_from_chat(&wf);
    common::assert_ended(&s);
    let plans = calls_of(&h, K::Plan);
    assert_eq!(plans.len(), 3, "first plan, the revision, its repair");
    assert!(plans[1]
        .render_prompt()
        .contains("In addressedComments give each issueId"));
    let repair = plans[2].render_prompt();
    assert!(repair.contains("PLAN.REVIEW_ISSUE_UNADDRESSED"), "{repair}");
    assert!(repair.contains("LIMIT_KEY"), "{repair}");
}

/// An answer that neither says how the issue was fixed nor why it is out of scope is sent
/// back; the re-review is told to check the answers first and not to raise them again.
#[test]
fn each_issue_is_answered_fixed_or_out_of_scope_and_the_re_review_checks_the_answers() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push(
        K::Review,
        review(
            "request_changes",
            vec![
                issue(
                    "LIMIT_KEY",
                    "blocking",
                    "The plan never says what the limit is keyed on.",
                ),
                issue(
                    "OLD_KEYS",
                    "major",
                    "Keys issued before this change are not migrated.",
                ),
            ],
        ),
    );
    let mut vague = tamma_workflows::documents::examples::valid_example(K::Plan);
    vague["addressedComments"] = json!([
        {"issueId": "LIMIT_KEY", "response": "fixed: the limit is keyed on the account id."},
        {"issueId": "OLD_KEYS", "response": "Noted."},
    ]);
    let mut answered = vague.clone();
    answered["addressedComments"][1]["response"] =
        json!("out of scope: the request covers new limits only, not existing keys.");
    h.agent.push_body(
        K::Plan,
        tamma_workflows::documents::examples::valid_example(K::Plan),
    );
    h.agent.push_body(K::Plan, vague);
    h.agent.push_body(K::Plan, answered);
    let s = start_from_chat(&wf);
    common::assert_ended(&s);
    let plans = calls_of(&h, K::Plan);
    assert_eq!(plans.len(), 3, "first plan, the revision, its repair");
    let revision = plans[1].render_prompt();
    assert!(revision.contains("start it with \"fixed:\""), "{revision}");
    assert!(revision.contains("\"out of scope:\""), "{revision}");
    let repair = plans[2].render_prompt();
    assert!(repair.contains("review issue OLD_KEYS"), "{repair}");
    assert!(!repair.contains("review issue LIMIT_KEY"), "{repair}");
    let reviews = calls_of(&h, K::Review);
    assert_eq!(reviews.len(), 2);
    let re_review = &reviews[1].brief;
    assert!(
        re_review.contains("do not raise an answered issue again"),
        "{re_review}"
    );
    assert!(re_review.contains("OLD_KEYS [major]"), "{re_review}");
}

/// A blocker the reviewer later calls minor stays a blocker across rounds: two minor reports
/// of it in a row never approve the plan.
#[test]
fn a_blocker_downgraded_twice_still_blocks() {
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
    for _ in 0..2 {
        h.agent.push(
            K::Review,
            review(
                "request_changes",
                vec![issue(
                    "LIMIT_KEY",
                    "minor",
                    "still open: the key is still not stated.",
                )],
            ),
        );
    }
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["reason"], "RoundsExhausted", "{task}");
    let docs = wf
        .document_list(json!({"workflow_id": id, "document_type": "review"}))
        .unwrap();
    let severities: Vec<Value> = docs["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["envelope"]["body"]["issues"][0]["severity"].clone())
        .collect();
    assert_eq!(severities, vec![json!("blocking"); 3], "{severities:?}");
}

/// Answers from two clarity checks in one run both reach the planner.
#[test]
fn answers_from_two_clarity_checks_both_reach_the_planner() {
    let h = Harness::new();
    let wf = h.open();
    // Below the clarity check's own acceptance level: the person accepts or revises it.
    wf.governance_dial_set(json!({"value": 30}), "local:test")
        .unwrap();
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({"score": 0.8, "threshold": 0.5, "recommendation": "clarify", "ambiguities": [
            {"id": "a1", "kind": "requirement", "impact": "high", "description": "Is the limit per account or per key?"}]}),
    );
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({"score": 0.8, "threshold": 0.5, "recommendation": "clarify", "ambiguities": [
            {"id": "a2", "kind": "acceptance", "impact": "medium", "description": "What does a limited caller get back?"}]}),
    );
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    // Accepts other stages' documents on the way to the next clarity-check task.
    let next = |wf: &tamma_workflows::Workflows| loop {
        let task = pending_task(wf, id);
        let clarity = task["kind"] == "clarification"
            || task["action_key"] == "document-type:ambiguity-assessment";
        if task.is_null() || clarity {
            return task;
        }
        respond(wf, &task, "accept", json!({}));
    };
    let task = next(&wf);
    assert_eq!(task["kind"], "clarification", "{task}");
    respond(
        &wf,
        &task,
        "accept",
        json!({"answers": [{"questionId": "a1", "answer": "Per account."}]}),
    );
    let task = next(&wf);
    assert_eq!(task["kind"], "acceptance", "{task}");
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Also say what a limited caller gets."}),
    );
    let task = next(&wf);
    assert_eq!(task["kind"], "clarification", "{task}");
    respond(
        &wf,
        &task,
        "accept",
        json!({"answers": [{"questionId": "a2", "answer": "HTTP 429."}]}),
    );
    loop {
        let task = pending_task(&wf, id);
        // A not-done question waits for the person and cannot be accepted.
        if task.is_null() || task["subject"]["kind"] == "not_done" {
            break;
        }
        respond(&wf, &task, "accept", json!({}));
    }
    let plan = &calls_of(&h, K::Plan)[0];
    for needle in [
        "Per account.",
        "HTTP 429.",
        "Is the limit per account or per key?",
    ] {
        assert!(
            plan.brief.contains(needle),
            "planner misses {needle:?}:\n{}",
            plan.brief
        );
    }
}

/// The v0.1.24 benchmark rounds, in generic words. Each review raised new major issues; the
/// rounds ran out; the person asked for another revision; the fourth plan did not fix the
/// two open issues because the planner never saw them. Now every revision gets the issues it
/// must answer, a re-review gets its earlier issues, and the person's revision keeps them.
/// When the rounds run out the plan stage's settler (the Orchestrator) decides; here it
/// hands the plan to the person.
#[test]
fn replay_of_a_plan_loop_that_ran_out_of_rounds() {
    let h = Harness::new();
    let wf = h.open();
    settle_reply(
        &h,
        "person",
        "The open issues need the person's call on scope.",
    );
    let rounds = [
        vec![
            issue(
                "CENT_RANGE",
                "blocking",
                "Converted cents can exceed the safe integer range.",
            ),
            issue(
                "STALE_INDEX",
                "major",
                "An update can overwrite a neighbouring record after an await.",
            ),
            issue(
                "NO_STORE_ALL",
                "major",
                "Only successful responses get the no-store header.",
            ),
            issue(
                "LOCAL_CHECK",
                "major",
                "The local runtime check is optional in the plan.",
            ),
            issue(
                "TWO_DECIMALS",
                "minor",
                "Original amounts are not shown with two decimals.",
            ),
        ],
        vec![
            issue(
                "RATE_TEXT",
                "major",
                "Rates are trimmed instead of stored as given.",
            ),
            issue(
                "CAP_TOO_LOW",
                "major",
                "The converted-total cap rejects values that fit.",
            ),
        ],
        vec![
            issue(
                "LEGACY_PARTS",
                "major",
                "Old records whose parts exceed their total defeat the bound.",
            ),
            issue(
                "DECODE_ERROR",
                "major",
                "A path-decoding error skips the no-store header.",
            ),
        ],
    ];
    for issues in rounds.iter().cloned() {
        h.agent.push(K::Review, review("request_changes", issues));
    }
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["reason"], "RoundsExhausted");
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["by"], &e["open_count"]),
        (&json!("person"), &json!("orchestrator"), &json!(2))
    );

    let plans = calls_of(&h, K::Plan);
    let reviews = calls_of(&h, K::Review);
    assert_eq!((plans.len(), reviews.len()), (3, 3));
    // Each revision is told which issues to answer, and each re-review what it raised before.
    for (round, issues) in rounds.iter().take(2).enumerate() {
        let revise = plans[round + 1].render_prompt();
        let check = reviews[round + 1].render_prompt();
        for i in issues {
            let tag = format!(
                "{} [{}]",
                i["id"].as_str().unwrap(),
                i["severity"].as_str().unwrap()
            );
            assert!(revise.contains(&tag), "round {round} planner misses {tag}");
            assert!(check.contains(&tag), "round {round} reviewer misses {tag}");
        }
        assert!(
            check.contains(REQUEST),
            "the reviewer judges against the request"
        );
    }

    // The person asks for another revision; the reviewer then approves with a follow-up.
    h.agent.push(
        K::Review,
        review(
            "request_changes",
            vec![issue(
                "ROUNDING_NOTE",
                "minor",
                "Document the rounding rule in the spec.",
            )],
        ),
    );
    let note = "Please address the open review comments and continue.";
    let r = respond(&wf, &task, "request_revision", json!({"feedback": note}));
    common::assert_ended(&status(&wf, r["workflow"]["workflow_id"].as_str().unwrap()));
    let plans = calls_of(&h, K::Plan);
    assert_eq!(plans.len(), 4);
    let fourth = plans[3].render_prompt();
    for open in ["LEGACY_PARTS [major]", "DECODE_ERROR [major]"] {
        assert!(
            fourth.contains(open),
            "the fourth plan misses {open}:\n{fourth}"
        );
    }
    assert!(fourth.contains(note));
    assert!(fourth.contains("In addressedComments give each issueId"));
    let fifth_review = calls_of(&h, K::Review)[3].render_prompt();
    assert!(
        fifth_review.contains("LEGACY_PARTS [major]"),
        "{fifth_review}"
    );
}

fn reviews_of(wf: &tamma_workflows::Workflows, id: &str) -> Vec<Value> {
    wf.document_list(json!({"workflow_id": id, "document_type": "review"}))
        .unwrap()["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["envelope"]["body"].clone())
        .collect()
}

fn issue_of(id: &str, severity: &str, category: &str, description: &str) -> Value {
    json!({"id": id, "severity": severity, "category": category,
           "description": description, "proposedAction": format!("Fix {id}.")})
}

/// A plan: the example, with `summary` and an answer to each of `answered`.
fn plan_with(summary: &str, answered: &[&str]) -> Value {
    let mut plan = tamma_workflows::documents::examples::valid_example(K::Plan);
    plan["summary"] = json!(summary);
    plan["addressedComments"] = json!(answered
        .iter()
        .map(|id| json!({"issueId": id, "response": format!("fixed: the plan now handles {id}.")}))
        .collect::<Vec<_>>());
    plan
}

const FIRST: &str = "First plan.";

/// Round 1 of the tabby-shaped loop (synthetic): a correctness issue and a test issue.
fn round_one() -> Scripted {
    review(
        "request_changes",
        vec![
            issue_of(
                "PATCH_NULL_BODY",
                "major",
                "correctness",
                "A null PATCH body returns 500, not 400.",
            ),
            issue_of(
                "NO_NULL_TEST",
                "major",
                "test",
                "No test sends a null PATCH body.",
            ),
        ],
    )
}

/// One run: round 1, a revision (`revision` summary, both issues answered), then `rest`.
fn run_loop(revision: &str, rest: Vec<Scripted>) -> (Harness, tamma_workflows::Workflows, String) {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push_body(K::Plan, plan_with(FIRST, &[]));
    h.agent.push_body(
        K::Plan,
        plan_with(revision, &["PATCH_NULL_BODY", "NO_NULL_TEST"]),
    );
    h.agent.push(K::Review, round_one());
    for r in rest {
        h.agent.push(K::Review, r);
    }
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    (h, wf, id)
}

fn repeat_of(id: &str, category: &str, description: &str) -> Scripted {
    review(
        "request_changes",
        vec![issue_of(id, "major", category, description)],
    )
}

/// Shaped like the tabby smoke run's plan loop (synthetic): the planner answers each issue
/// "fixed:" in a changed plan, and the next review raises one again.
#[test]
fn an_answered_issue_comes_back_only_with_a_reason() {
    // A test issue repeated with no reason, twice: one repair turn, then a follow-up only.
    let (h, wf, id) = run_loop(
        "Revised plan.",
        vec![
            repeat_of("NO_NULL_TEST", "test", "No test sends a null PATCH body."),
            repeat_of("NO_NULL_TEST", "test", "No test sends a null PATCH body."),
        ],
    );
    common::assert_ended(&status(&wf, &id));
    assert_eq!(calls_of(&h, K::Plan).len(), 2, "one revision, no loop");
    let reviews = calls_of(&h, K::Review);
    assert_eq!(reviews.len(), 3, "review, re-review, its repair");
    assert!(
        reviews[1]
            .brief
            .contains("start its description with \"still open:\""),
        "{}",
        reviews[1].brief
    );
    let repair = reviews[2].render_prompt();
    assert!(
        repair.contains("issue NO_NULL_TEST was answered"),
        "{repair}"
    );
    let stored = reviews_of(&wf, &id);
    let last = stored.last().unwrap();
    assert_eq!(last["verdict"], "approve", "{last}");
    assert_eq!(
        last["issues"][0]["severity"], "minor",
        "a follow-up: {last}"
    );

    // A correctness issue repeated with no reason is never demoted: the plan goes back.
    let (h, wf, id) = run_loop(
        "Revised plan.",
        vec![
            repeat_of(
                "PATCH_NULL_BODY",
                "correctness",
                "A null PATCH body returns 500.",
            ),
            repeat_of(
                "PATCH_NULL_BODY",
                "correctness",
                "A null PATCH body returns 500.",
            ),
        ],
    );
    assert_eq!(calls_of(&h, K::Plan).len(), 3, "sent back, not approved");
    let stored = reviews_of(&wf, &id);
    assert_eq!(stored[1]["verdict"], "request_changes", "{:?}", stored[1]);
    assert_eq!(stored[1]["issues"][0]["severity"], "major");

    // The repair turn's reply is not a review: the issue stays blocking.
    let (h, wf, id) = run_loop(
        "Revised plan.",
        vec![
            repeat_of("NO_NULL_TEST", "test", "No test sends a null PATCH body."),
            Scripted::Raw("not a review".into()),
        ],
    );
    assert_eq!(calls_of(&h, K::Plan).len(), 3, "sent back, not approved");
    let stored = reviews_of(&wf, &id);
    assert_eq!(stored[1]["verdict"], "request_changes", "{:?}", stored[1]);
    assert_eq!(stored[1]["issues"][0]["severity"], "major");

    // A reason in any letter case keeps it open without a repair turn.
    let (h, wf, id) = run_loop(
        "Revised plan.",
        vec![repeat_of(
            "NO_NULL_TEST",
            "test",
            "Still Open - the added test sends an empty object, not null.",
        )],
    );
    assert_eq!(calls_of(&h, K::Review).len(), 3, "no repair turn");
    assert_eq!(
        calls_of(&h, K::Plan).len(),
        3,
        "the reason sends the plan back"
    );
    let stored = reviews_of(&wf, &id);
    assert_eq!(stored[1]["issues"][0]["severity"], "major");

    // "fixed:" on a plan that did not change answers nothing: no repair, still blocking.
    let (h, wf, id) = run_loop(
        FIRST,
        vec![repeat_of(
            "NO_NULL_TEST",
            "test",
            "No test sends a null PATCH body.",
        )],
    );
    assert_eq!(calls_of(&h, K::Review).len(), 3, "no repair turn");
    let stored = reviews_of(&wf, &id);
    assert_eq!(stored[1]["verdict"], "request_changes", "{:?}", stored[1]);
    assert_eq!(stored[1]["issues"][0]["severity"], "major");
}

// --- Settle: who decides when the review rounds run out -------------------------------------

/// A settle answer from the Orchestrator.
fn settle_reply(h: &Harness, decision: &str, reason: &str) {
    h.chat.push(tamma_workflows::ports::ChatReply {
        text: json!({"decision": decision, "reason": reason}).to_string(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 8,
    });
}

/// The settle turns asked of the Orchestrator.
fn settle_turns(h: &Harness) -> Vec<tamma_workflows::ports::ChatRequest> {
    h.chat
        .calls()
        .into_iter()
        .filter(|c| {
            c.workflow_id
                .as_deref()
                .is_some_and(|w| w.ends_with(":settle"))
        })
        .collect()
}

/// The roombook-move benchmark's plan rounds (v0.1.29, simplified): every review closed all
/// earlier issues and raised new correctness majors; the third review used up the rounds.
fn roombook_rounds() -> Vec<Vec<Value>> {
    vec![
        vec![
            issue(
                "move-persist-rollback-race",
                "blocking",
                "A failed write leaves the move applied.",
            ),
            issue(
                "move-candidate-overlap",
                "blocking",
                "Moved meetings are not checked against each other.",
            ),
            issue(
                "move-mixed-conflict-precedence",
                "major",
                "A taken date and a rule problem give the wrong status.",
            ),
            issue(
                "move-page-skipped-time",
                "major",
                "The page sends a skipped local time.",
            ),
            issue(
                "move-api-repeated-time",
                "major",
                "A repeated local time loses the chosen pass.",
            ),
            issue_of(
                "move-page-acceptance-wiring",
                "major",
                "test",
                "Page tests can pass without the real wiring.",
            ),
        ],
        vec![
            issue(
                "move-room-local-length",
                "major",
                "A clock change alters the meeting's local length.",
            ),
            issue(
                "move-page-repeated-hour-rendering",
                "major",
                "The grid shows a moved meeting under the wrong hour.",
            ),
        ],
        vec![
            issue(
                "move-ignore-all-selected-bookings",
                "major",
                "An old slot of an uncomputed meeting counts as taken.",
            ),
            issue(
                "move-overnight-conflict-across-clock-change",
                "major",
                "An end past midnight is checked on elapsed time.",
            ),
        ],
    ]
}

fn push_reviews(h: &Harness, rounds: Vec<Vec<Value>>) {
    for issues in rounds {
        h.agent.push(K::Review, review("request_changes", issues));
    }
}

fn settled(h: &Harness) -> Vec<Value> {
    h.events_of("DOCUMENT.REVIEW.SETTLED")
}

/// This run's rounds: the open issues are correctness majors, so the Orchestrator may not
/// accept; it grants the one extra revision, and the next review approves. Nobody is asked.
#[test]
fn settle_grants_one_more_revision_and_the_plan_converges() {
    let h = Harness::new();
    let wf = h.open();
    push_reviews(&h, roombook_rounds());
    h.agent.push(K::Review, review("approve", vec![]));
    settle_reply(
        &h,
        "revise",
        "Each round closed every earlier issue; two small fixes remain.",
    );
    let s = start_from_chat(&wf);
    common::assert_ended(&s);

    assert_eq!(
        calls_of(&h, K::Plan).len(),
        4,
        "three reviewed plans and the extra revision"
    );
    let turns = settle_turns(&h);
    assert_eq!(turns.len(), 1);
    let prompt = &turns[0].prompt;
    // Accept is not offered with correctness majors open; the request and rounds go along.
    assert!(!prompt.contains("\"accept\""), "{prompt}");
    assert!(prompt.contains("\"revise\""), "{prompt}");
    assert!(prompt.contains(REQUEST), "{prompt}");
    assert!(
        prompt.contains("move-overnight-conflict-across-clock-change"),
        "{prompt}"
    );
    assert_eq!(turns[0].allowed_tools, Some(Vec::new()), "no tools");

    let events = settled(&h);
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert_eq!(
        (&e["decision"], &e["mode"], &e["by"]),
        (
            &json!("revise"),
            &json!("orchestrator"),
            &json!("orchestrator")
        )
    );
    assert_eq!(
        (&e["accept_allowed"], &e["revise_allowed"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(
        (&e["open_count"], &e["protected_count"]),
        (&json!(2), &json!(2))
    );
    assert_eq!(
        e["open_issues"][0]["id"],
        "move-ignore-all-selected-bookings"
    );
    // Ids, counts, the decision and the mode: no plan text and no reason.
    let wire = e.to_string();
    assert!(!wire.contains("elapsed time"), "{wire}");
    assert!(!wire.contains("two small fixes"), "{wire}");
    // The revision answers the open issues.
    let fourth = calls_of(&h, K::Plan)[3].render_prompt();
    assert!(
        fourth.contains("move-overnight-conflict-across-clock-change [major]"),
        "{fourth}"
    );
}

/// The store's fourth round raised one more correctness major. The extra round is spent and
/// accept is not allowed, so the plan goes to the person without another turn.
#[test]
fn after_the_extra_round_an_open_correctness_major_goes_to_the_person() {
    let h = Harness::new();
    let wf = h.open();
    push_reviews(&h, roombook_rounds());
    h.agent.push(
        K::Review,
        review(
            "request_changes",
            vec![issue(
                "move-page-shared-half-hour-slot",
                "major",
                "A moved meeting can be hidden in a shared cell.",
            )],
        ),
    );
    settle_reply(&h, "revise", "Converging; one more round.");
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["reason"], "RoundsExhausted");
    assert_eq!(
        settle_turns(&h).len(),
        1,
        "no turn when nothing but the person is allowed"
    );
    let events = settled(&h);
    assert_eq!(events.len(), 2);
    assert_eq!(
        (&events[1]["decision"], &events[1]["by"]),
        (&json!("person"), &json!("rule"))
    );
    assert_eq!(
        (&events[1]["accept_allowed"], &events[1]["revise_allowed"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(events[1]["extra_rounds_used"], 1);

    // The person's revision starts a new budget, extra round included.
    h.agent.push(K::Review, review("approve", vec![]));
    let r = respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Go on."}),
    );
    common::assert_ended(&status(&wf, r["workflow"]["workflow_id"].as_str().unwrap()));
}

/// Majors outside security, safety and correctness may be accepted: the plan goes on to
/// its acceptance gate and the issues stay on the stored review as follow-ups.
#[test]
fn settle_accepts_when_only_unprotected_majors_remain() {
    let h = Harness::new();
    let wf = h.open();
    push_reviews(
        &h,
        (0..3)
            .map(|n| {
                vec![issue_of(
                    &format!("DOCS_{n}"),
                    "major",
                    "documentation",
                    "The spec page is not updated.",
                )]
            })
            .collect(),
    );
    settle_reply(&h, "accept", "Only documentation follow-ups remain.");
    let s = start_from_chat(&wf);
    common::assert_ended(&s);
    assert_eq!(calls_of(&h, K::Plan).len(), 3, "no extra revision");
    assert!(settle_turns(&h)[0].prompt.contains("\"accept\""));
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["accept_allowed"]),
        (&json!("accept"), &json!(true))
    );
    let id = s["workflow_id"].as_str().unwrap();
    let last = reviews_of(&wf, id).pop().unwrap();
    assert_eq!(
        last["verdict"], "request_changes",
        "the review itself is kept as written"
    );
    assert_eq!(last["issues"][0]["id"], "DOCS_2");
}

/// The Orchestrator may hand it to the person; its reason is on the escalation card.
#[test]
fn settle_hands_the_plan_to_the_person_with_its_reason() {
    let h = Harness::new();
    let wf = h.open();
    push_reviews(&h, roombook_rounds());
    settle_reply(
        &h,
        "person",
        "The planner and reviewer disagree on the clock-change rule.",
    );
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["reason"], "RoundsExhausted");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("disagree on the clock-change rule"),
        "{summary}"
    );
    assert_eq!(calls_of(&h, K::Plan).len(), 3);
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["by"]),
        (&json!("person"), &json!("orchestrator"))
    );
}

/// Accept with a correctness major open is refused: the person decides.
#[test]
fn an_accept_with_a_protected_blocker_open_is_refused() {
    let h = Harness::new();
    let wf = h.open();
    push_reviews(&h, roombook_rounds());
    settle_reply(&h, "accept", "Good enough.");
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["reason"], "RoundsExhausted");
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["accept_refused"], &e["accept_allowed"]),
        (&json!("person"), &json!(true), &json!(false))
    );
}

/// After the extra round only accept or the person remain: another "revise" is not allowed,
/// and an unreadable answer is the person's too.
#[test]
fn the_extra_round_is_granted_once_and_unreadable_answers_go_to_the_person() {
    let h = Harness::new();
    let wf = h.open();
    push_reviews(
        &h,
        (0..4)
            .map(|n| {
                vec![issue_of(
                    &format!("TEST_{n}"),
                    "major",
                    "test",
                    "A case has no test.",
                )]
            })
            .collect(),
    );
    settle_reply(&h, "revise", "One more round.");
    settle_reply(&h, "revise", "And another.");
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["reason"], "RoundsExhausted");
    assert_eq!(calls_of(&h, K::Plan).len(), 4, "exactly one extra revision");
    let turns = settle_turns(&h);
    assert_eq!(turns.len(), 2);
    assert!(
        !turns[1].prompt.contains("\"revise\""),
        "{}",
        turns[1].prompt
    );
    let events = settled(&h);
    assert_eq!(
        (&events[1]["decision"], &events[1]["invalid_answer"]),
        (&json!("person"), &json!(true))
    );

    // No scripted answer at all: the reply is not a decision.
    let h = Harness::new();
    let wf = h.open();
    push_reviews(&h, roombook_rounds());
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["reason"], "RoundsExhausted");
    assert_eq!(settled(&h)[0]["invalid_answer"], true);
}

/// CI check: every built-in stage with a review cap says who settles it when its rounds run
/// out. The workflow decides; there is no default.
#[test]
fn every_stage_with_a_review_cap_declares_its_settler() {
    use tamma_workflows::engine::{catalog, StageDef};
    let mut capped = 0;
    for def in catalog() {
        for stage in &def.stages {
            if let StageDef::Lifecycle { spec, .. } = stage {
                if spec.reviewers > 0 {
                    capped += 1;
                    assert!(
                        spec.settle.is_some(),
                        "{} stage {} has a review cap but no settle declaration",
                        def.id,
                        spec.stage_id
                    );
                }
            }
        }
    }
    assert!(capped > 0, "the catalog has reviewed stages");
}

// --- Team settle: the coding run's plan stage is settled by its team -------------------------

/// A coding run (its plan stage declares the team) in a fresh Git repository.
fn start_coding_run(h: &Harness, repo: &std::path::Path) -> (tamma_workflows::Workflows, String) {
    let wf = h.open();
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1", "project_id": "proj",
                   "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                   "input": {"original_request": REQUEST}}),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    (wf, id)
}

fn vote_reply(h: &Harness, vote: &str, reason: &str, objections: &[&str]) {
    h.chat.push(tamma_workflows::ports::ChatReply {
        text: json!({"vote": vote, "reason": reason, "objections": objections}).to_string(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 8,
    });
}

fn documentation_rounds() -> Vec<Vec<Value>> {
    (0..3)
        .map(|n| {
            vec![issue_of(
                &format!("DOCS_{n}"),
                "major",
                "documentation",
                "The spec page is not updated.",
            )]
        })
        .collect()
}

/// Every member votes accept with no objection: the plan is accepted. Each member votes on
/// its own turn key, the author and the reviewer on their own account and model.
#[test]
fn the_team_accepts_only_when_every_member_does() {
    let (h, repo) = Harness::new().with_git();
    push_reviews(&h, documentation_rounds());
    for _ in 0..3 {
        vote_reply(&h, "accept", "Only documentation follow-ups remain.", &[]);
    }
    let (_wf, _id) = start_coding_run(&h, &repo);
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["mode"], &e["by"], &e["quorum"]),
        (
            &json!("accept"),
            &json!("team"),
            &json!("team"),
            &json!(true)
        )
    );
    let members: Vec<&str> = e["votes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["member"].as_str().unwrap())
        .collect();
    assert_eq!(members, ["orchestrator", "planner", "reviewer-1"]);
    assert!(
        !e.to_string().contains("follow-ups remain"),
        "no reasons in the event"
    );
    let turns = settle_turns_of(&h);
    assert_eq!(turns.len(), 3);
    assert!(
        turns[0].model.is_none(),
        "the Orchestrator follows its own routing"
    );
    for t in &turns[1..] {
        let pin = t.model.as_ref().expect("a member votes on its own route");
        assert_eq!(
            (pin.instance_id.as_str(), pin.model.as_str()),
            ("scripted", "scripted-model")
        );
        assert!(t.prompt.contains("of this run's team"), "{}", t.prompt);
    }
    assert_eq!(calls_of(&h, K::Plan).len(), 3, "no extra revision");
    assert!(
        !calls_of(&h, K::TestSpec).is_empty(),
        "the run went on past the plan"
    );
}

/// One objection blocks accept: the plan gets the extra revision.
#[test]
fn one_objection_sends_the_plan_back_for_the_extra_round() {
    let (h, repo) = Harness::new().with_git();
    push_reviews(&h, documentation_rounds());
    h.agent.push(K::Review, review("approve", vec![]));
    vote_reply(&h, "accept", "Fine.", &[]);
    vote_reply(&h, "accept", "Fine.", &[]);
    vote_reply(&h, "accept", "The spec page matters here.", &["DOCS_2"]);
    let (_wf, _id) = start_coding_run(&h, &repo);
    let e = &settled(&h)[0];
    assert_eq!(e["decision"], "revise");
    assert_eq!(e["votes"][2]["objections"], json!(["DOCS_2"]));
    assert_eq!(calls_of(&h, K::Plan).len(), 4, "the extra revision");
}

/// A vote for the person, or a missing vote, goes to the person; so does a unanimous accept
/// while a correctness major is open.
#[test]
fn the_team_fails_closed_to_the_person() {
    // One member asks for the person.
    let (h, repo) = Harness::new().with_git();
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", &[]);
    vote_reply(&h, "person", "The person should weigh the docs.", &[]);
    vote_reply(&h, "revise", "One more.", &[]);
    let (wf, id) = start_coding_run(&h, &repo);
    let task = pending_task(&wf, &id);
    assert_eq!(task["reason"], "RoundsExhausted");
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("planner: The person should weigh"));
    assert_eq!(settled(&h)[0]["quorum"], true);

    // The reviewer's vote is unreadable: no quorum.
    let (h, repo) = Harness::new().with_git();
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", &[]);
    vote_reply(&h, "accept", "Fine.", &[]);
    let (wf, id) = start_coding_run(&h, &repo);
    assert_eq!(pending_task(&wf, &id)["reason"], "RoundsExhausted");
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["quorum"]),
        (&json!("person"), &json!(false))
    );
    assert_eq!(e["votes"][2]["invalid"], true);

    // Correctness majors open: a unanimous accept is refused.
    let (h, repo) = Harness::new().with_git();
    push_reviews(&h, roombook_rounds());
    for _ in 0..3 {
        vote_reply(&h, "accept", "Good enough.", &[]);
    }
    let (wf, id) = start_coding_run(&h, &repo);
    assert_eq!(pending_task(&wf, &id)["reason"], "RoundsExhausted");
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["accept_refused"], &e["accept_allowed"]),
        (&json!("person"), &json!(true), &json!(false))
    );
}

/// The settle turns of a team (one turn key per member).
fn settle_turns_of(h: &Harness) -> Vec<tamma_workflows::ports::ChatRequest> {
    h.chat
        .calls()
        .into_iter()
        .filter(|c| {
            c.workflow_id
                .as_deref()
                .is_some_and(|w| w.contains(":settle"))
        })
        .collect()
}
