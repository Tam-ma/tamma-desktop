//! The plan review converges: every stage sees the person's request and their clarity-check
//! answers, the reviewer judges the plan against that scope with its earlier issues in hand,
//! and a person's "request revision" after the rounds ran out keeps the open issues.
#![allow(clippy::disallowed_types)]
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
/// When the rounds run out the plan stage's team settles it; the open correctness majors are
/// a red flag, so the Orchestrator decides, and here it hands the plan to the person.
#[test]
fn replay_of_a_plan_loop_that_ran_out_of_rounds() {
    let h = Harness::new();
    let wf = h.open();
    team_votes(&h, ["revise", "person", "revise"]);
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
        (&e["decision"], &e["decided_by"], &e["open_count"]),
        (&json!("person"), &json!("orchestrator_red_flag"), &json!(2))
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
//
// Every flow's plan stage settles as a team: the Orchestrator, the author (the planner) and
// the reviewer vote in that order. A strict majority decides unless there is a red flag; a
// red flag, a tie or too few valid votes hands the decision to the Orchestrator.

/// A chat reply. `answered_by` overrides who answered (account, and the model its provider
/// reported); otherwise the scripted chat says the reply went to the pinned account and model,
/// or `scripted` / `scripted-chat` for the Orchestrator.
fn chat_reply(h: &Harness, text: Value, answered_by: Option<(&str, &str)>) {
    h.chat.push(tamma_workflows::ports::ChatReply {
        models: tamma_workflows::ports::TurnModels::new(None, None, answered_by.map(|(_, m)| m)),
        text: text.to_string(),
        tool_calls: Vec::new(),
        provider_instance_id: answered_by.map(|(i, _)| i.to_owned()),
        output_tokens: 8,
    });
}

/// The planner and the reviewer on accounts and models of their own, apart from the
/// Orchestrator's (`scripted` / `scripted-chat`): three distinct voters.
fn distinct_accounts(h: &Harness) {
    h.agent.set_route(K::Plan, "planner-acct", "planner-model");
    h.agent
        .set_route(K::Review, "reviewer-acct", "reviewer-model");
}

/// The Orchestrator's decision for the team.
fn settle_reply(h: &Harness, decision: &str, reason: &str) {
    chat_reply(h, json!({"decision": decision, "reason": reason}), None);
}

/// One member's vote, with extra fields (`red_flag`, `objections`).
fn vote_reply(h: &Harness, vote: &str, reason: &str, extra: Value) {
    let mut v = json!({"vote": vote, "reason": reason});
    for (k, x) in extra.as_object().into_iter().flatten() {
        v[k] = x.clone();
    }
    chat_reply(h, v, None);
}

/// The three members' votes: Orchestrator, author, reviewer.
fn team_votes(h: &Harness, votes: [&str; 3]) {
    for (vote, who) in votes.iter().zip(["orchestrator", "author", "reviewer"]) {
        vote_reply(h, vote, &format!("The {who}'s view."), json!({}));
    }
}

/// The Orchestrator's settle decisions (not the votes).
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

/// The team's vote turns, in order.
fn vote_turns(h: &Harness) -> Vec<tamma_workflows::ports::ChatRequest> {
    h.chat
        .calls()
        .into_iter()
        .filter(|c| c.message_id.contains(":settle:r") && c.message_id.contains(":vote:"))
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

fn set_dial(wf: &tamma_workflows::Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

/// Accepts every pending acceptance task of the stages before the plan (a low dial asks
/// for them), and returns the first other pending task.
fn past_early_gates(wf: &tamma_workflows::Workflows, id: &str) -> Value {
    for _ in 0..8 {
        let task = pending_task(wf, id);
        if task["kind"] != "acceptance" {
            return task;
        }
        respond(wf, &task, "accept", json!({}));
    }
    panic!("the run never got past its early gates");
}

/// This run's rounds: the open correctness majors are a red flag, so the Orchestrator decides
/// for the team, and grants the one extra revision. Revise is `review.settle.revise` (30),
/// within the default dial (75): nobody is asked, and the next review approves.
#[test]
fn settle_grants_one_more_revision_and_the_plan_converges() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, roombook_rounds());
    h.agent.push(K::Review, review("approve", vec![]));
    team_votes(&h, ["accept", "accept", "revise"]);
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
    // Each member votes in its own turn: the author and the reviewer strictly on the account
    // and model of their accepted turns, the Orchestrator on its own routing.
    let votes = vote_turns(&h);
    let slots: Vec<&str> = votes
        .iter()
        .map(|v| v.message_id.rsplit(':').next().unwrap())
        .collect();
    assert_eq!(slots, ["orchestrator", "author", "reviewer-1"]);
    assert_eq!(
        (votes[0].model.is_none(), votes[0].strict_pin),
        (true, false)
    );
    for v in &votes[1..] {
        let pin = v.model.as_ref().unwrap();
        assert_eq!(
            (pin.instance_id.as_str(), pin.model.as_str(), v.strict_pin),
            if v.message_id.ends_with(":author") {
                ("planner-acct", "planner-model", true)
            } else {
                ("reviewer-acct", "reviewer-model", true)
            }
        );
        assert_eq!(v.allowed_tools, Some(Vec::new()), "no tools");
    }
    assert!(
        votes[1].prompt.contains("You vote as author"),
        "{}",
        votes[1].prompt
    );
    assert!(votes[1].prompt.contains("red flag"), "{}", votes[1].prompt);

    let turns = settle_turns(&h);
    assert_eq!(turns.len(), 1);
    let prompt = &turns[0].prompt;
    assert!(prompt.contains("The team raised a red flag"), "{prompt}");
    assert!(prompt.contains("tamma-team-votes"), "{prompt}");
    assert!(prompt.contains("The reviewer's view."), "{prompt}");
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
        (&e["decision"], &e["mode"], &e["decided_by"]),
        (
            &json!("revise"),
            &json!("team"),
            &json!("orchestrator_red_flag")
        )
    );
    assert_eq!(
        (
            &e["action"],
            &e["action_level"],
            &e["dial"],
            &e["needs_person"]
        ),
        (
            &json!("review.settle.revise"),
            &json!(30),
            &json!(75),
            &json!(false)
        )
    );
    assert_eq!(
        (
            &e["review_red_flag"],
            &e["red_flag_slots"],
            &e["members"],
            &e["valid_votes"]
        ),
        (&json!(true), &json!([]), &json!(3), &json!(3))
    );
    assert_eq!(e["red_flag_issue_ids"], json!(["issue-1", "issue-2"]));
    assert_eq!(
        e["votes"][2],
        json!({"slot": "reviewer-1", "vote": "revise", "valid": true, "red_flag": false, "objections": [], "voter": 2})
    );
    assert_eq!(e["risk"], "protected");
    // Ids, counts, votes and who decided: no plan text and no reason.
    let wire = e.to_string();
    assert!(!wire.contains("elapsed time"), "{wire}");
    assert!(!wire.contains("two small fixes"), "{wire}");
    assert!(!wire.contains("'s view"), "{wire}");
    let fourth = calls_of(&h, K::Plan)[3].render_prompt();
    assert!(
        fourth.contains("move-overnight-conflict-across-clock-change [major]"),
        "{fourth}"
    );
}

/// The store's fourth round raised one more correctness major. The extra round is spent;
/// the Orchestrator accepts, which is `review.settle.accept_protected` (90): above the
/// default dial, so the acceptance gate asks the person. Their accept completes it.
#[test]
fn accepting_with_a_protected_issue_open_asks_the_person_at_the_default_dial() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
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
    team_votes(&h, ["revise", "revise", "revise"]);
    settle_reply(&h, "revise", "Converging; one more round.");
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "accept", "One small page fix; good enough.");
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let turns = settle_turns(&h);
    assert_eq!(turns.len(), 2);
    assert!(
        !turns[1].prompt.contains("\"revise\""),
        "the extra round is spent"
    );
    let events = settled(&h);
    assert_eq!(events.len(), 2);
    assert_eq!(
        (
            &events[1]["decision"],
            &events[1]["action"],
            &events[1]["action_level"],
            &events[1]["needs_person"]
        ),
        (
            &json!("accept"),
            &json!("review.settle.accept_protected"),
            &json!(90),
            &json!(true)
        )
    );
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "acceptance", "{task}");
    assert!(
        task["reason"]
            .as_str()
            .unwrap()
            .contains("review.settle.accept_protected"),
        "{task}"
    );
    let r = respond(&wf, &task, "accept", json!({}));
    common::assert_ended(&status(&wf, r["workflow"]["workflow_id"].as_str().unwrap()));
}

/// At a dial of 90 or more the same accept goes ahead without the person.
#[test]
fn a_high_dial_lets_the_settler_accept_with_a_protected_issue_open() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 95);
    push_reviews(&h, roombook_rounds());
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(
        &h,
        "accept",
        "Both issues are edge cases the tests will catch.",
    );
    let s = start_from_chat(&wf);
    common::assert_ended(&s);
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["action"], &e["needs_person"], &e["dial"]),
        (
            &json!("review.settle.accept_protected"),
            &json!(false),
            &json!(95)
        )
    );
    assert_eq!(calls_of(&h, K::Plan).len(), 3, "no extra revision");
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

/// No red flag: a strict majority of the team decides, with no Orchestrator decision turn.
/// Accepting with majors outside the protected categories open is
/// `review.settle.accept_major` (60): within the default dial it goes ahead, and the issues
/// stay on the stored review as follow-ups. At a dial of 50 the acceptance gate asks.
#[test]
fn a_team_majority_accepts_unprotected_majors_and_the_dial_decides_whether_to_ask() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    team_votes(&h, ["accept", "revise", "accept"]);
    let s = start_from_chat(&wf);
    common::assert_ended(&s);
    assert_eq!(calls_of(&h, K::Plan).len(), 3, "no extra revision");
    assert!(settle_turns(&h).is_empty(), "the majority decided");
    let e = &settled(&h)[0];
    assert_eq!(
        (
            &e["decision"],
            &e["decided_by"],
            &e["action"],
            &e["risk"],
            &e["needs_person"]
        ),
        (
            &json!("accept"),
            &json!("majority"),
            &json!("review.settle.accept_major"),
            &json!("major"),
            &json!(false)
        )
    );
    assert_eq!(
        (&e["review_red_flag"], &e["red_flag_issue_ids"]),
        (&json!(false), &json!([]))
    );
    let id = s["workflow_id"].as_str().unwrap();
    let last = reviews_of(&wf, id).pop().unwrap();
    assert_eq!(
        last["verdict"], "request_changes",
        "the review itself is kept as written"
    );
    assert_eq!(last["issues"][0]["id"], "DOCS_2");
    let finalized = common::status(&wf, id);
    assert_eq!(finalized["review_history"][2]["settled"], "accept");

    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 50);
    push_reviews(&h, documentation_rounds());
    team_votes(&h, ["accept", "accept", "accept"]);
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["kind"], "acceptance", "{task}");
    assert_eq!(settled(&h)[0]["needs_person"], true);
    let id = s["workflow_id"].as_str().unwrap();
    assert!(common::status(&wf, id)["review_history"][2]["settled"].is_null());
    respond(&wf, &task, "accept", json!({}));
    assert_eq!(
        common::status(&wf, id)["review_history"][2]["settled"],
        "accept"
    );
}

/// One member's red flag on an open issue hands the decision to the Orchestrator, even
/// against a majority; the event names the slot and the issue. Objections without a red flag
/// are only recorded.
#[test]
fn a_members_red_flag_hands_the_decision_to_the_orchestrator() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", json!({"objections": ["DOCS_2"]}));
    vote_reply(&h, "accept", "Fine.", json!({"red_flag": false}));
    vote_reply(
        &h,
        "revise",
        "The spec page is the deliverable here.",
        json!({"red_flag": true, "objections": ["DOCS_2"]}),
    );
    settle_reply(&h, "accept", "The page can follow.");
    let s = start_from_chat(&wf);
    common::assert_ended(&s);
    let turns = settle_turns(&h);
    assert_eq!(turns.len(), 1);
    assert!(
        turns[0]
            .prompt
            .contains("The spec page is the deliverable here."),
        "the Orchestrator sees the votes"
    );
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["decision"], &e["action"]),
        (
            &json!("orchestrator_red_flag"),
            &json!("accept"),
            &json!("review.settle.accept_major")
        )
    );
    assert_eq!(
        (
            &e["review_red_flag"],
            &e["red_flag_slots"],
            &e["red_flag_issue_ids"]
        ),
        (&json!(false), &json!(["reviewer-1"]), &json!(["issue-1"]))
    );
    assert_eq!(e["votes"][0]["objections"], json!(["issue-1"]));
    assert_eq!(e["votes"][0]["red_flag"], false);
    assert!(!e.to_string().contains("deliverable"), "no reasons");

    // Objections alone: the majority still decides.
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", json!({"objections": ["DOCS_2"]}));
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({"objections": ["DOCS_2"]}));
    common::assert_ended(&start_from_chat(&wf));
    assert_eq!(settled(&h)[0]["decided_by"], "majority");
}

/// No strict majority of all members: a split, an invalid vote (a malformed red flag), or a
/// vote another account answered. The Orchestrator decides alone.
#[test]
fn without_a_majority_the_orchestrator_decides() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    team_votes(&h, ["accept", "revise", "person"]);
    settle_reply(&h, "accept", "The documentation can follow.");
    common::assert_ended(&start_from_chat(&wf));
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["decision"]),
        (&json!("orchestrator_no_majority"), &json!("accept"))
    );
    assert!(settle_turns(&h)[0]
        .prompt
        .contains("The team has no majority"));

    // Two accepts of three, but one is invalid: not a majority of all members.
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(
        &h,
        "accept",
        "Fine.",
        json!({"red_flag": "yes", "objections": ["DOCS_2"]}),
    );
    vote_reply(&h, "revise", "Not yet.", json!({}));
    settle_reply(&h, "revise", "One more round.");
    let s = start_from_chat(&wf);
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["valid_votes"], &e["votes"][1]["valid"]),
        (&json!("orchestrator_no_majority"), &json!(2), &json!(false))
    );
    assert_eq!(
        e["red_flag_slots"],
        json!([]),
        "a malformed red flag raises none"
    );
    drop(s);

    // The reviewer's vote came from another account: it is not the reviewer's.
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({}));
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Fine."}),
        Some(("someone-else", "reviewer-model")),
    );
    settle_reply(&h, "accept", "Good enough.");
    common::assert_ended(&start_from_chat(&wf));
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["votes"][2]["valid"]),
        (&json!("orchestrator_no_majority"), &json!(false))
    );
}

/// A `safety` issue (the review contract's new category) is protected: a red flag.
#[test]
fn a_safety_issue_is_protected() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(
        &h,
        (0..3)
            .map(|n| {
                vec![issue_of(
                    &format!("SAFE_{n}"),
                    "major",
                    "safety",
                    "A failed move can leave two meetings in one room.",
                )]
            })
            .collect(),
    );
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "accept", "Good enough.");
    let s = start_from_chat(&wf);
    let e = &settled(&h)[0];
    assert_eq!(
        (
            &e["risk"],
            &e["decided_by"],
            &e["action"],
            &e["needs_person"]
        ),
        (
            &json!("protected"),
            &json!("orchestrator_red_flag"),
            &json!("review.settle.accept_protected"),
            &json!(true)
        )
    );
    assert_eq!(e["red_flag_issue_ids"], json!(["issue-1"]));
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["kind"], "acceptance");
}

/// Revise above the dial: the escalation card asks the person to allow the extra round.
#[test]
fn a_revise_above_the_dial_asks_the_person_first() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 20);
    push_reviews(&h, roombook_rounds());
    team_votes(&h, ["revise", "revise", "revise"]);
    settle_reply(&h, "revise", "Converging; one more round.");
    let s = start_from_chat(&wf);
    let task = past_early_gates(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["reason"], "RoundsExhausted", "{task}");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("the Orchestrator chose one more revision round"),
        "{summary}"
    );
    assert!(
        summary.contains("Your automation level asks you first"),
        "{summary}"
    );
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["needs_person"], &e["action_level"]),
        (&json!("revise"), &json!(true), &json!(30))
    );
    assert_eq!(
        calls_of(&h, K::Plan).len(),
        3,
        "no revision without the person"
    );
}

/// The Orchestrator may hand it to the person; its reason is on the escalation card. A
/// majority for the person does the same, with the members' reasons.
#[test]
fn settle_hands_the_plan_to_the_person_with_its_reason() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, roombook_rounds());
    team_votes(&h, ["accept", "revise", "revise"]);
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
        summary.contains("the Orchestrator handed it to you"),
        "{summary}"
    );
    assert!(
        summary.contains("disagree on the clock-change rule"),
        "{summary}"
    );
    assert_eq!(calls_of(&h, K::Plan).len(), 3);
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decision"], &e["decided_by"], &e["action"]),
        (
            &json!("person"),
            &json!("orchestrator_red_flag"),
            &Value::Null
        )
    );

    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    team_votes(&h, ["person", "person", "accept"]);
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("the team's majority handed it to you"),
        "{summary}"
    );
    assert!(
        summary.contains("orchestrator: The orchestrator's view."),
        "{summary}"
    );
    assert!(
        !summary.contains("reviewer's view"),
        "only the majority's reasons"
    );
    assert_eq!(settled(&h)[0]["decided_by"], "majority");
}

/// Code decided: a revise once the extra round is spent, or an unreadable answer, goes to
/// the person by rule, with the rule's message on the card instead of the model's words.
#[test]
fn refused_and_unreadable_answers_go_to_the_person_by_rule() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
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
    // The first settle: the majority grants the extra round. The second: revise is no longer
    // allowed, so no vote counts and the Orchestrator's revise is refused.
    team_votes(&h, ["revise", "revise", "revise"]);
    team_votes(&h, ["revise", "revise", "revise"]);
    settle_reply(&h, "revise", "Looks complete and ready to ship.");
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["reason"], "RoundsExhausted");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("No more revision rounds are allowed."),
        "{summary}"
    );
    assert!(!summary.contains("ready to ship"), "{summary}");
    assert!(!summary.contains("handed it to you"), "{summary}");
    assert_eq!(calls_of(&h, K::Plan).len(), 4, "exactly one extra revision");
    let events = settled(&h);
    assert_eq!(
        (&events[0]["decision"], &events[0]["decided_by"]),
        (&json!("revise"), &json!("majority"))
    );
    assert_eq!(
        (
            &events[1]["decision"],
            &events[1]["decided_by"],
            &events[1]["invalid_answer"],
            &events[1]["valid_votes"]
        ),
        (&json!("person"), &json!("rule"), &json!(true), &json!(0))
    );

    // No scripted answer at all: neither the votes nor the Orchestrator's reply count.
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, roombook_rounds());
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["reason"], "RoundsExhausted");
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("The settle answer could not be read."));
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["valid_votes"]),
        (&json!("rule"), &json!(0))
    );
}

/// A revise the automation level asked about: the person's "request revision" grants exactly
/// that one round, inside the same budget, with the open issues and their note. The next time
/// the rounds run out, revise is no longer offered.
#[test]
fn approving_a_gated_revise_grants_exactly_that_round() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 20);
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
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "revise", "Converging; one more round.");
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "person", "Still one open correctness issue.");
    let s = start_from_chat(&wf);
    let id = s["workflow_id"].as_str().unwrap();
    let task = past_early_gates(&wf, id);
    assert_eq!(task["reason"], "RoundsExhausted", "{task}");
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Go ahead with the extra round."}),
    );
    let task = past_early_gates(&wf, id);
    assert_eq!(task["reason"], "RoundsExhausted", "{task}");
    assert_eq!(calls_of(&h, K::Plan).len(), 4, "exactly one more revision");
    let fourth = calls_of(&h, K::Plan)[3].render_prompt();
    assert!(
        fourth.contains("move-overnight-conflict-across-clock-change [major]"),
        "{fourth}"
    );
    assert!(
        fourth.contains("Go ahead with the extra round."),
        "{fourth}"
    );
    let turns = settle_turns(&h);
    assert_eq!(
        turns.len(),
        2,
        "the same budget: settle runs right after the next review"
    );
    assert!(
        !turns[1].prompt.contains("\"revise\""),
        "the extra round is spent"
    );
    let events = settled(&h);
    assert_eq!(
        (
            &events[1]["extra_rounds_used"],
            &events[1]["revise_allowed"]
        ),
        (&json!(1), &json!(false))
    );
}

/// The acceptance gate checks the settle's accept again with a fresh policy read: a dial
/// lowered after the settle still asks, and the routing records the settle's action and level.
#[test]
fn the_acceptance_gate_checks_the_settle_action_again() {
    let h = Harness::new();
    let id = {
        let wf = h.open();
        set_dial(&wf, 95);
        push_reviews(&h, roombook_rounds());
        team_votes(&h, ["accept", "accept", "accept"]);
        settle_reply(
            &h,
            "accept",
            "Both issues are edge cases the tests will catch.",
        );
        h.faults.arm("lifecycle.settle.after_commit", 1);
        let err = wf
            .workflow_start(
                json!({"definition_id": "adl.plan", "issue_id": "ISSUE-1", "project_id": "proj",
                       "input": {"original_request": REQUEST}}),
                "local:test",
            )
            .unwrap_err();
        assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
        assert_eq!(
            settled(&h)[0]["needs_person"],
            false,
            "within the dial at settle"
        );
        set_dial(&wf, 60);
        wf.recover().unwrap()["resumed"][0]["workflow_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let wf = h.open();
    let task = pending_task(&wf, &id);
    assert_eq!(task["kind"], "acceptance", "{task}");
    assert!(
        task["reason"]
            .as_str()
            .unwrap()
            .contains("review.settle.accept_protected, at level 90"),
        "{task}"
    );
    let routed = h.events_of("ORC.ACCEPTANCE.ROUTED");
    let plan = routed.last().unwrap();
    assert_eq!(
        (&plan["action"], &plan["threshold"], &plan["decision"]),
        (
            &json!("review.settle.accept_protected"),
            &json!(90),
            &json!("route_human")
        )
    );
    let audit = h.events_of("DECISION.AUDIT.MADE");
    assert!(
        audit
            .iter()
            .any(|e| e.to_string().contains("review.settle.accept_protected")),
        "{audit:?}"
    );

    // Not lowered: both are within the dial, and the stricter action is still the one recorded.
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 95);
    push_reviews(&h, roombook_rounds());
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "accept", "Good enough.");
    common::assert_ended(&start_from_chat(&wf));
    let routed = h.events_of("ORC.ACCEPTANCE.ROUTED");
    let plan = routed.last().unwrap();
    assert_eq!(
        (&plan["action"], &plan["threshold"], &plan["decision"]),
        (
            &json!("review.settle.accept_protected"),
            &json!(90),
            &json!("self_accept")
        )
    );
}

/// The person sends a gated settle accept back: the open issues stay in front of the author,
/// with their note.
#[test]
fn sending_a_gated_accept_back_keeps_the_open_issues() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, roombook_rounds());
    h.agent.push(K::Review, review("approve", vec![]));
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "accept", "Good enough.");
    let s = start_from_chat(&wf);
    let task = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(task["kind"], "acceptance");
    let r = respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Fix the clock-change rule first."}),
    );
    let wf_id = r["workflow"]["workflow_id"].as_str().unwrap();
    let next_acc = pending_task(&wf, wf_id);
    assert_eq!(
        next_acc["kind"], "acceptance",
        "revised plan acceptance must go to the person after a revision request"
    );
    respond(&wf, &next_acc, "accept", json!({}));
    common::assert_ended(&status(&wf, wf_id));
    let fourth = calls_of(&h, K::Plan)[3].render_prompt();
    assert!(
        fourth.contains("move-overnight-conflict-across-clock-change [major]"),
        "{fourth}"
    );
    assert!(
        fourth.contains("Fix the clock-change rule first."),
        "{fourth}"
    );
}

/// One account and model is one voter, however many seats it holds: two seats on one
/// identity cannot outvote the third, and one identity alone never makes a majority.
#[test]
fn seats_that_share_an_account_and_model_are_one_voter() {
    // The Orchestrator and the planner on one account and model; the reviewer on another.
    let h = Harness::new();
    let wf = h.open();
    h.agent.set_route(K::Plan, "acct-a", "opus");
    h.agent.set_route(K::Review, "acct-b", "gpt");
    push_reviews(&h, documentation_rounds());
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Fine."}),
        Some(("acct-a", "opus")),
    );
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({}));
    settle_reply(&h, "revise", "One more round.");
    start_from_chat(&wf);
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["identities"], &e["valid_identities"]),
        (&json!("orchestrator_no_majority"), &json!(2), &json!(2))
    );
    assert_eq!(
        e["votes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["voter"].clone())
            .collect::<Vec<_>>(),
        vec![json!(0), json!(0), json!(1)]
    );
    assert!(!e.to_string().contains("acct-"), "no account names");

    // Everyone on one account and model: unanimous, but a single voter.
    let h = Harness::new();
    let wf = h.open();
    h.agent.set_route(K::Plan, "solo", "m");
    h.agent.set_route(K::Review, "solo", "m");
    push_reviews(&h, documentation_rounds());
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Fine."}),
        Some(("solo", "m")),
    );
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "accept", "Fine.", json!({}));
    settle_reply(&h, "accept", "The documentation can follow.");
    common::assert_ended(&start_from_chat(&wf));
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["identities"], &e["valid_votes"]),
        (&json!("orchestrator_no_majority"), &json!(1), &json!(3))
    );
    assert_eq!(settle_turns(&h).len(), 1, "the Orchestrator decided");

    // The reviewer on the planner's account and model, and they disagree: that voter has
    // no vote, so the Orchestrator's accept alone is not a majority.
    let h = Harness::new();
    let wf = h.open();
    push_reviews(&h, documentation_rounds());
    team_votes(&h, ["accept", "revise", "accept"]);
    settle_reply(&h, "revise", "One more round.");
    start_from_chat(&wf);
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["identities"], &e["valid_identities"]),
        (&json!("orchestrator_no_majority"), &json!(2), &json!(1))
    );
}

/// A vote answered on the pinned account but another model is not the member's vote.
#[test]
fn a_vote_from_another_model_is_not_counted() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "accept", "Fine.", json!({}));
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Fine."}),
        Some(("reviewer-acct", "a-smaller-model")),
    );
    common::assert_ended(&start_from_chat(&wf));
    let e = &settled(&h)[0];
    assert_eq!(e["votes"][2]["valid"], false);
    // Two of three distinct voters still agree: the invalid vote counts as a dissent.
    assert_eq!(e["decided_by"], "majority");
}

/// A lost vote (its turn failed) never lowers the bar: it counts like a dissent, so the
/// remaining two seats decide only when they agree.
#[test]
fn a_lost_vote_does_not_hand_the_majority_to_the_others() {
    let h = Harness::new();
    let wf = h.open();
    distinct_accounts(&h);
    push_reviews(&h, documentation_rounds());
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({}));
    h.chat.push_failure(); // the reviewer's vote turn fails
    settle_reply(&h, "accept", "Good enough.");
    common::assert_ended(&start_from_chat(&wf));
    let e = &settled(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["members"], &e["valid_votes"]),
        (&json!("orchestrator_no_majority"), &json!(3), &json!(2))
    );
}

/// CI check: every built-in stage with a review cap says who settles it when its rounds run
/// out, and every flow's reviewed stages settle as a team.
#[test]
fn every_stage_with_a_review_cap_declares_its_settler() {
    use tamma_workflows::engine::{catalog, StageDef};
    use tamma_workflows::lifecycle::Settle;
    let mut capped = 0;
    for def in catalog() {
        for stage in &def.stages {
            assert!(
                stage.settle_declared(),
                "{} stage {} has a review cap but no settle declaration",
                def.id,
                stage.id()
            );
            if stage.has_review_cap() {
                capped += 1;
                if let StageDef::Lifecycle { spec, .. } = stage {
                    assert_eq!(
                        spec.settle,
                        Some(Settle::Team),
                        "{} stage {}",
                        def.id,
                        spec.stage_id
                    );
                }
            }
        }
    }
    assert!(
        capped >= 3,
        "both flows' plan stages and the diff review stage are reviewed"
    );
}

#[test]
fn one_person_approval_settles_a_rounds_exhausted_plan() {
    let h = Harness::new();
    let wf = h.open();
    for n in 0..3 {
        h.agent.push(
            K::Review,
            review(
                "request_changes",
                vec![issue(
                    &format!("R{n}"),
                    "blocking",
                    "Specify the reset window.",
                )],
            ),
        );
    }
    let started = start_from_chat(&wf);
    let id = started["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["reason"], "RoundsExhausted");
    // The approved document must settle directly. If any producer is called, fail
    // at its journal boundary so the regression does not get stuck retrying.
    h.faults.arm("lifecycle.produce.after_commit", 1);
    respond(&wf, &task, "accept", json!({}));
    assert_eq!(calls_of(&h, K::Review).len(), 3);
    let after = status(&wf, id);
    assert!(after["accepted"]["plan"].is_string(), "{after}");
}

#[test]
fn person_approval_and_issue_text_survive_a_plan_review_round() {
    let h = Harness::new();
    let wf = h.open();
    let question = "May the limiter use a fixed UTC window?";
    let answer = "Use a sliding window measured from the oldest request.";
    let issue_text = "Specify how the sliding window expires requests.";
    h.agent.push_body(K::Plan, json!({"needsPerson": question}));
    h.agent.push(
        K::Review,
        review("request_changes", vec![issue("R9", "major", issue_text)]),
    );
    let started = start_from_chat(&wf);
    let task = pending_task(&wf, started["workflow_id"].as_str().unwrap());
    respond(&wf, &task, "accept", json!({"feedback": answer}));
    let producers = calls_of(&h, K::Plan);
    assert!(producers[1].render_prompt().contains(answer));
    let revision = producers[2].render_prompt();
    assert!(revision.contains(answer), "{revision}");
    assert!(
        revision.contains(issue_text) && revision.contains("R9"),
        "{revision}"
    );
    let reviewers = calls_of(&h, K::Review);
    assert!(reviewers.len() >= 2);
    for reviewer in reviewers {
        assert!(reviewer.render_prompt().contains(answer));
    }
}

#[test]
fn a_repeated_clarification_uses_the_persons_existing_reply() {
    let h = Harness::new();
    let wf = h.open();
    let ambiguity = json!({"score":0.8, "threshold":0.5, "recommendation":"clarify",
        "ambiguities":[{"id":"a1","kind":"requirement","impact":"high",
            "description":"Is the limit per account or per key?"}]});
    h.agent.push_body(K::AmbiguityAssessment, ambiguity.clone());
    h.agent.push_body(K::AmbiguityAssessment, ambiguity);
    let started = wf
        .workflow_start(
            json!({
                "definition_id":"adl.plan", "issue_id":"local-8271d147-8508-4112-85a5-e51fd0d00879",
                "project_id":"proj", "input":{"original_request":REQUEST}
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let card = pending_task(&wf, id);
    let reply = "Apply the limit once per account.";
    respond(&wf, &card, "request_revision", json!({"feedback":reply}));
    assert_ne!(pending_task(&wf, id)["kind"], "clarification");
    assert_eq!(card["title"], "Clarify requirements");
    for kind in [K::Plan, K::Review] {
        assert!(calls_of(&h, kind)[0].render_prompt().contains(reply));
    }
}

#[test]
fn plan_revision_recovers_required_review_text_when_ephemeral_notes_were_lost() {
    let h = Harness::new();
    let wf = h.open();
    let text = "Describe how duplicate keys preserve their original ordering.";
    h.agent.push(
        K::Review,
        review("request_changes", vec![issue("R9", "major", text)]),
    );
    h.agent.push_body(K::Plan, plan_with("Draft plan", &[]));
    h.agent.push_body(
        K::Plan,
        json!({"needsPerson": "Should the existing sort stay stable?"}),
    );
    let started = start_from_chat(&wf);
    let id = started["workflow_id"].as_str().unwrap();
    let card = pending_task(&wf, id);
    assert_eq!(card["reason"], "NeedsPerson", "{card}");
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE lifecycle_runs SET context = json_set(context, '$.notes', json('[]'))
         WHERE workflow_id = ?1 AND stage_id = 'plan'",
        [id],
    )
    .unwrap();
    // Interrupt after the producer turn so the test measures exactly the first prompt.
    h.faults.arm("lifecycle.produce.after_commit", 1);
    let _ = wf.task_respond(
        json!({
            "task_id": card["task_id"], "expected_revision": card["revision"],
            "command_id": "restore-review-notes", "response": "request_revision",
            "feedback": "Yes, retain stable ordering."
        }),
        "local:test",
    );
    let revision = calls_of(&h, K::Plan).pop().unwrap().render_prompt();
    assert!(
        revision.contains("R9 [major]") && revision.contains(text),
        "{revision}"
    );
}

#[test]
fn plan_only_completion_repair_supersedes_the_old_plan_review() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push(
        K::Review,
        review(
            "approve",
            vec![issue("R9", "major", "Describe resetting the rate window.")],
        ),
    );
    let started = start_from_chat(&wf);
    let id = started["workflow_id"].as_str().unwrap();
    assert_eq!(
        started["escalation"]["failed_checks"],
        json!(["review"]),
        "{started}"
    );
    let prior_generation = started["review_history"][0]["generation"].as_i64().unwrap();
    respond(&wf, &pending_task(&wf, id), "request_revision", json!({}));
    let fixed = status(&wf, id);
    let history = fixed["review_history"].as_array().unwrap();
    assert_eq!(history.len(), 2, "{history:?}");
    assert_eq!(history[0]["stage"], history[1]["stage"]);
    assert_eq!(history[0]["generation"], prior_generation);
    assert_eq!(history[1]["generation"], prior_generation + 1);
    let review = fixed["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "review")
        .unwrap();
    assert_eq!(review["ok"], true, "{fixed}");
}

/// Recovering from `ValidationExhausted` (via either `request_revision` or `accept`) must not
/// spend the stage's regular `max_rounds` review budget.
#[test]
fn validation_exhausted_recovery_does_not_spend_review_rounds() {
    for decision in ["request_revision", "accept"] {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        // Round 0: 3 invalid plan drafts (initial + 2 repairs) -> ValidationExhausted.
        for _ in 0..3 {
            h.agent.push_body(K::Plan, json!({"bogus": true}));
        }
        // After human recovery (round 1), reviewer requests changes twice (the full max_rounds = 2
        // budget) and approves on the third review without triggering settle or RoundsExhausted.
        for n in 0..2 {
            h.agent.push(
                K::Review,
                review(
                    "request_changes",
                    vec![issue(&format!("REV_{n}"), "major", "Clarify rollback.")],
                ),
            );
        }
        h.agent.push(K::Review, review("approve", vec![]));

        let started = start_from_chat(&wf);
        let id = started["workflow_id"].as_str().unwrap();
        let task = pending_task(&wf, id);
        assert_eq!(task["reason"], "ValidationExhausted", "{decision}: {task}");

        let payload = if decision == "request_revision" {
            json!({"feedback": "Emit a valid plan JSON."})
        } else {
            json!({})
        };
        respond(&wf, &task, decision, payload);
        common::assert_ended(&status(&wf, id));

        assert!(
            h.events_of("DOCUMENT.REVIEW.SETTLED").is_empty(),
            "{decision}: ValidationExhausted retry must not spend regular review budget"
        );
        assert_eq!(
            calls_of(&h, K::Review).len(),
            3,
            "{decision}: both regular revision rounds plus final approval must run"
        );
    }
}

/// When a reviewed stage has `spec.settle.is_none()`, exhausting `max_rounds` escalates directly
/// with `LifecycleOutcome::RoundsExhausted` (no settle turn) and a person's `request_revision`
/// starts a fresh review budget.
#[test]
fn spec_without_settler_escalates_rounds_exhausted_and_resets_budget_on_revision() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    // Pause at ambiguity clarification so we can clear `settle` on the persisted `plan` stage
    // before it runs (testing the `spec.settle.is_none()` branch directly in lifecycle.rs).
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({
            "score": 0.8,
            "threshold": 0.5,
            "recommendation": "clarify",
            "ambiguities": [{
                "id": "a1",
                "kind": "requirement",
                "impact": "high",
                "description": "Confirm window type."
            }]
        }),
    );
    // Rounds 0, 1, 2 exhaust the initial budget -> RoundsExhausted #1.
    // Rounds 3, 4, 5 exhaust the person's fresh budget -> RoundsExhausted #2.
    // Round 6 approves after second person revision.
    for n in 0..6 {
        h.agent.push(
            K::Review,
            review(
                "request_changes",
                vec![issue(&format!("NS_{n}"), "major", "Add failure recovery.")],
            ),
        );
    }
    h.agent.push(K::Review, review("approve", vec![]));

    let started = start_from_chat(&wf);
    let id = started["workflow_id"].as_str().unwrap();
    let clarify = pending_task(&wf, id);
    assert_eq!(clarify["kind"], "clarification", "{clarify}");

    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let raw_graph: String = db
        .query_row(
            "SELECT graph FROM workflows WHERE workflow_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let mut graph: Value = serde_json::from_str(&raw_graph).unwrap();
    let mut cleared = false;
    for stage in graph.as_array_mut().unwrap() {
        if stage["spec"]["stage_id"] == "plan" {
            stage["spec"]["settle"] = Value::Null;
            cleared = true;
        }
    }
    assert!(cleared, "plan stage not found in graph: {graph}");
    db.execute(
        "UPDATE workflows SET graph = ?2 WHERE workflow_id = ?1",
        rusqlite::params![id, graph.to_string()],
    )
    .unwrap();
    drop(db);

    respond(
        &wf,
        &clarify,
        "accept",
        json!({"answers": [{"questionId": "a1", "answer": "Sliding window."}]}),
    );

    // 1. Initial budget exhausted (rounds 0, 1, 2 -> 3 reviews) -> RoundsExhausted without settle.
    let esc1 = pending_task(&wf, id);
    assert_eq!(esc1["kind"], "escalation", "{esc1}");
    assert_eq!(esc1["reason"], "RoundsExhausted", "{esc1}");
    assert!(
        esc1["subject"]["evidence"]["settle"].is_null(),
        "no settler should have run: {esc1}"
    );
    assert!(h.events_of("DOCUMENT.REVIEW.SETTLED").is_empty());
    assert!(h.chat.calls().is_empty());
    assert_eq!(calls_of(&h, K::Review).len(), 3);

    // 2. Person requests revision -> fresh review budget (rounds 3, 4, 5 -> 3 more reviews).
    respond(
        &wf,
        &esc1,
        "request_revision",
        json!({"feedback": "Address failure recovery thoroughly."}),
    );
    let esc2 = pending_task(&wf, id);
    assert_eq!(esc2["reason"], "RoundsExhausted", "{esc2}");
    assert_eq!(
        calls_of(&h, K::Review).len(),
        6,
        "fresh review budget must allow full max_rounds revisions before escalating again"
    );
    assert!(h.events_of("DOCUMENT.REVIEW.SETTLED").is_empty());

    // 3. Second person revision -> round 6 approves and workflow finishes cleanly.
    respond(
        &wf,
        &esc2,
        "request_revision",
        json!({"feedback": "Final pass."}),
    );
    common::assert_ended(&status(&wf, id));
    assert_eq!(calls_of(&h, K::Review).len(), 7);
}

/// Every later stage gets the plan whole, so its size is bounded where it is accepted: a plan
/// over the bound goes back to the planner with a violation that says what is too big, and is
/// never stored.
#[test]
fn an_oversized_plan_is_sent_back_and_never_stored() {
    let h = Harness::new();
    let wf = h.open();
    let tasks: Vec<Value> = (1..=60)
        .map(|n| {
            json!({"id": format!("T{n}"), "title": format!("Step {n}"), "files": ["src/a.rs"],
                   "testIntent": "t".repeat(2000), "dependsOn": []})
        })
        .collect();
    let oversized = json!({"summary": "Too long.", "tasks": tasks});
    assert!(oversized.to_string().len() > tamma_workflows::documents::MAX_PROMPT_DOCUMENT_BYTES);
    h.agent.push_body(K::Plan, oversized);
    let s = start_from_chat(&wf);
    common::assert_ended(&s);
    let repairs = h.events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED");
    assert!(
        repairs
            .iter()
            .any(|r| r["violation_codes"] == json!(["PLAN.TOO_LARGE"])),
        "{repairs:?}"
    );
    let plans = calls_of(&h, K::Plan);
    let repair = plans[1].render_prompt();
    assert!(
        repair.contains("PLAN.TOO_LARGE") && repair.contains("at most 48 KiB"),
        "{repair}"
    );
    let stored = wf
        .document_list(json!({"document_type": "plan"}))
        .unwrap()
        .to_string();
    assert!(!stored.contains("Too long."), "{stored}");
}
