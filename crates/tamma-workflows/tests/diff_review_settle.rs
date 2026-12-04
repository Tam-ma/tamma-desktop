//! End-to-end tests for team settle on diff review (`adl.issue-to-pr`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{ChatReply, ChatRequest, ImplementPhase, ImplementRequest, Scripted};

fn set_dial(wf: &tamma_workflows::Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

fn adl(wf: &tamma_workflows::Workflows, repo: &std::path::Path) -> Value {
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
    .unwrap()
}

/// Gives the implementer and diff reviewer distinct accounts and models from the Orchestrator
/// (`scripted`/`scripted-chat`), so each seat is a distinct voter.
fn distinct_accounts(h: &Harness) {
    h.implementer.set_route("impl-acct", "impl-model");
    h.agent
        .set_route(K::Review, "reviewer-acct", "reviewer-model");
}

fn issue_of(id: &str, severity: &str, category: &str, description: &str) -> Value {
    json!({
        "id": id,
        "severity": severity,
        "category": category,
        "description": description,
        "proposedAction": format!("Fix {id}."),
    })
}

/// Approves the plan review first, then queues each diff review round.
fn push_diff_reviews(h: &Harness, rounds: Vec<(&str, Vec<Value>)>) {
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    for (verdict, issues) in rounds {
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: verdict.into(),
                issues,
            },
        );
    }
}

fn doc_major_rounds() -> Vec<(&'static str, Vec<Value>)> {
    (0..3)
        .map(|n| {
            (
                "request_changes",
                vec![issue_of(
                    &format!("DOCS_{n}"),
                    "major",
                    "documentation",
                    "Document the new greeting module in README.md.",
                )],
            )
        })
        .collect()
}

fn minor_only_rounds() -> Vec<(&'static str, Vec<Value>)> {
    (0..3)
        .map(|n| {
            (
                "request_changes",
                vec![issue_of(
                    &format!("NIT_{n}"),
                    "minor",
                    "style",
                    "Rename the local variable for clarity.",
                )],
            )
        })
        .collect()
}

fn protected_rounds(category: &'static str) -> Vec<(&'static str, Vec<Value>)> {
    (0..3)
        .map(|n| {
            (
                "request_changes",
                vec![issue_of(
                    &format!("PROT_{n}"),
                    "major",
                    category,
                    "Overflow when greeting count exceeds u32::MAX.",
                )],
            )
        })
        .collect()
}

fn chat_reply(h: &Harness, body: Value, route: Option<(&str, &str)>) {
    h.chat.push(ChatReply {
        text: body.to_string(),
        tool_calls: Vec::new(),
        provider_instance_id: route.map(|(id, _)| id.to_owned()),
        model: route.map(|(_, m)| m.to_owned()),
        output_tokens: 16,
    });
}

fn vote_reply(h: &Harness, vote: &str, reason: &str, extra: Value) {
    let mut body = json!({"vote": vote, "reason": reason});
    if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    chat_reply(h, body, None);
}

fn team_votes(h: &Harness, votes: [&str; 3]) {
    let labels = ["orchestrator", "author", "reviewer"];
    for (vote, who) in votes.into_iter().zip(labels) {
        vote_reply(h, vote, &format!("The {who}'s view."), json!({}));
    }
}

fn settle_reply(h: &Harness, decision: &str, reason: &str) {
    chat_reply(h, json!({"decision": decision, "reason": reason}), None);
}

fn settled_events(h: &Harness) -> Vec<Value> {
    h.events_of("DOCUMENT.REVIEW.SETTLED")
}

fn vote_turns(h: &Harness) -> Vec<ChatRequest> {
    h.chat
        .calls()
        .into_iter()
        .filter(|c| c.message_id.contains(":settle:") && c.message_id.contains(":vote:"))
        .collect()
}

fn orchestrator_settle_turns(h: &Harness) -> Vec<ChatRequest> {
    h.chat
        .calls()
        .into_iter()
        .filter(|c| c.message_id.contains(":settle:") && !c.message_id.contains(":vote:"))
        .collect()
}

fn fixes(h: &Harness) -> Vec<ImplementRequest> {
    h.implementer
        .calls()
        .into_iter()
        .filter(|r| r.phase == ImplementPhase::Fix)
        .collect()
}

/// Accepts every early gate (e.g. implement / push / doc acceptance at low dials) until
/// reaching a task whose kind matches `want_kind` or whose reason matches `want_reason`.
fn advance_to_task(
    wf: &tamma_workflows::Workflows,
    id: &str,
    stop: impl Fn(&Value) -> bool,
) -> Value {
    for _ in 0..20 {
        let task = pending_task(wf, id);
        if stop(&task) {
            return task;
        }
        respond(wf, &task, "accept", json!({}));
    }
    panic!("never reached target task for {id}");
}

/// Cap reached with non-protected major issues: a 2-of-3 team majority accepts with strict
/// pinning on the implementer and reviewer's accepted turns, no Orchestrator fallback turn,
/// and the event carries no free text, diff text, paths, file names or account names.
#[test]
fn diff_cap_reached_team_majority_accepts_and_advances_to_delivery() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/secret_greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    push_diff_reviews(&h, doc_major_rounds());
    team_votes(&h, ["accept", "accept", "revise"]);

    let run = adl(&wf, &repo);
    common::assert_ended(&run);

    // Three vote turns, no Orchestrator fallback turn.
    let votes = vote_turns(&h);
    assert_eq!(votes.len(), 3, "orchestrator, author, reviewer-1");
    assert!(
        orchestrator_settle_turns(&h).is_empty(),
        "majority decided without Orchestrator fallback"
    );
    assert!(!votes[0].strict_pin && votes[0].model.is_none());
    assert!(votes[1].strict_pin);
    assert_eq!(
        votes[1]
            .model
            .as_ref()
            .map(|p| (p.instance_id.as_str(), p.model.as_str())),
        Some(("impl-acct", "impl-model"))
    );
    assert!(votes[2].strict_pin);
    assert_eq!(
        votes[2]
            .model
            .as_ref()
            .map(|p| (p.instance_id.as_str(), p.model.as_str())),
        Some(("reviewer-acct", "reviewer-model"))
    );
    // The prompt carries the diff context; the event carries none of it.
    assert!(
        votes[0].prompt.contains("secret_greeting.rs"),
        "prompt gives voters the diff context:\n{}",
        votes[0].prompt
    );

    let events = settled_events(&h);
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert_eq!(
        (
            &e["stage_id"],
            &e["mode"],
            &e["decided_by"],
            &e["decision"],
            &e["action"],
            &e["action_level"],
            &e["risk"],
            &e["needs_person"],
            &e["identities"],
            &e["valid_identities"],
            &e["members"],
            &e["valid_votes"],
        ),
        (
            &json!("diff_review"),
            &json!("team"),
            &json!("majority"),
            &json!("accept"),
            &json!("review.settle.diff.accept_major"),
            &json!(70),
            &json!("major"),
            &json!(false),
            &json!(3),
            &json!(3),
            &json!(3),
            &json!(3),
        )
    );
    assert_eq!(
        (
            &e["review_red_flag"],
            &e["red_flag_slots"],
            &e["red_flag_issue_ids"]
        ),
        (&json!(false), &json!([]), &json!([]))
    );
    let wire = e.to_string();
    for forbidden in [
        "secret_greeting.rs",
        "src/",
        "pub fn greet",
        "orchestrator's view",
        "README.md",
        "impl-acct",
        "reviewer-acct",
    ] {
        assert!(
            !wire.contains(forbidden),
            "event leaked {forbidden:?}: {wire}"
        );
    }

    // Stored review keeps its request_changes verdict and open issues as follow-ups.
    let review_id = run["accepted"]["diff_review"].as_str().unwrap();
    let stored = wf.document_get(json!({"document_id": review_id})).unwrap();
    assert_eq!(stored["envelope"]["body"]["verdict"], "request_changes");
    assert_eq!(stored["envelope"]["body"]["issues"][0]["id"], "DOCS_2");

    // Delivery ran (push, pr, merge).
    assert!(!h.forge.performed().is_empty());
}

/// Cap reached: team majority chooses `revise`, grants 1 extra fix round, and the next
/// diff review approves and completes the run.
#[test]
fn diff_cap_reached_team_majority_revises_and_converges() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    let mut rounds = doc_major_rounds();
    rounds.push(("approve", vec![]));
    push_diff_reviews(&h, rounds);
    team_votes(&h, ["revise", "revise", "accept"]);

    let run = adl(&wf, &repo);
    common::assert_ended(&run);
    assert_eq!(
        fixes(&h).len(),
        3,
        "2 budgeted fix rounds + 1 settle extra round"
    );
    assert!(orchestrator_settle_turns(&h).is_empty());
    let e = &settled_events(&h)[0];
    assert_eq!(
        (
            &e["decided_by"],
            &e["decision"],
            &e["action"],
            &e["action_level"]
        ),
        (
            &json!("majority"),
            &json!("revise"),
            &json!("review.settle.revise"),
            &json!(30),
        )
    );
}

/// Both a review red flag (protected category: correctness / safety / security / other /
/// missing) and a member's vote red flag hand the decision to the Orchestrator.
#[test]
fn a_red_flag_hands_diff_settle_to_the_orchestrator() {
    // 1. Open protected issue (safety): overrides unanimous accept votes.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    push_diff_reviews(&h, protected_rounds("safety"));
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "accept", "Guarded by caller invariants.");

    let run = adl(&wf, &repo);
    common::assert_ended(&run);
    let turns = orchestrator_settle_turns(&h);
    assert_eq!(turns.len(), 1);
    assert!(turns[0].prompt.contains("red flag"), "{}", turns[0].prompt);
    let e = &settled_events(&h)[0];
    assert_eq!(
        (
            &e["decided_by"],
            &e["decision"],
            &e["action"],
            &e["action_level"],
            &e["review_red_flag"],
            &e["red_flag_issue_ids"],
        ),
        (
            &json!("orchestrator_red_flag"),
            &json!("accept"),
            &json!("review.settle.diff.accept_protected"),
            &json!(95),
            &json!(true),
            &json!(["PROT_2"]),
        )
    );

    // 2. Member's vote red_flag on an open non-protected issue overrides 2-of-3 accept majority.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    push_diff_reviews(&h, doc_major_rounds());
    vote_reply(
        &h,
        "accept",
        "Looks fine.",
        json!({"objections": ["DOCS_2"]}),
    );
    vote_reply(&h, "accept", "Docs can wait.", json!({"red_flag": false}));
    vote_reply(
        &h,
        "revise",
        "The public API contract is undocumented.",
        json!({"red_flag": true, "objections": ["DOCS_2"]}),
    );
    settle_reply(&h, "accept", "Follow-up ticket covers the docs.");

    common::assert_ended(&adl(&wf, &repo));
    assert_eq!(orchestrator_settle_turns(&h).len(), 1);
    let e = &settled_events(&h)[0];
    assert_eq!(
        (
            &e["decided_by"],
            &e["review_red_flag"],
            &e["red_flag_slots"],
            &e["red_flag_issue_ids"],
        ),
        (
            &json!("orchestrator_red_flag"),
            &json!(false),
            &json!(["reviewer-1"]),
            &json!(["DOCS_2"]),
        )
    );
    assert!(
        !e.to_string().contains("undocumented"),
        "no free text in event"
    );

    // 3. Objections without red_flag: recorded only, majority still decides.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    push_diff_reviews(&h, doc_major_rounds());
    vote_reply(&h, "accept", "Fine.", json!({"objections": ["DOCS_2"]}));
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({"objections": ["DOCS_2"]}));
    common::assert_ended(&adl(&wf, &repo));
    assert!(orchestrator_settle_turns(&h).is_empty());
    assert_eq!(settled_events(&h)[0]["decided_by"], "majority");
}

/// Seats sharing an (account, model) identity count as one voter, and only when they agree;
/// fewer than 2 distinct valid voters or a tie across distinct voters goes to the Orchestrator.
#[test]
fn one_identity_across_several_seats_hands_diff_settle_to_the_orchestrator() {
    // 1. Orchestrator and implementer share (acct-a, opus); reviewer is (acct-b, gpt).
    // Two distinct voters: 1 accept vs 1 revise -> tie -> Orchestrator decides.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    set_dial(&wf, 100);
    h.implementer.set_route("acct-a", "opus");
    h.agent.set_route(K::Review, "acct-b", "gpt");
    push_diff_reviews(&h, doc_major_rounds());
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Fine."}),
        Some(("acct-a", "opus")),
    );
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({}));
    settle_reply(&h, "accept", "Accepting after tie.");

    common::assert_ended(&adl(&wf, &repo));
    assert_eq!(orchestrator_settle_turns(&h).len(), 1);
    let e = &settled_events(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["identities"], &e["valid_identities"]),
        (&json!("orchestrator_no_majority"), &json!(2), &json!(2))
    );
    let voter_nums: Vec<Value> = e["votes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["voter"].clone())
        .collect();
    assert_eq!(voter_nums, vec![json!(0), json!(0), json!(1)]);
    assert!(
        !e.to_string().contains("acct-"),
        "no account names in event"
    );

    // 2. All 3 seats on one identity (solo, m): unanimous, but only 1 distinct voter (< 2).
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    set_dial(&wf, 100);
    h.implementer.set_route("solo", "m");
    h.agent.set_route(K::Review, "solo", "m");
    push_diff_reviews(&h, doc_major_rounds());
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Fine."}),
        Some(("solo", "m")),
    );
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "accept", "Fine.", json!({}));
    settle_reply(&h, "accept", "Single identity fallback.");

    common::assert_ended(&adl(&wf, &repo));
    assert_eq!(orchestrator_settle_turns(&h).len(), 1);
    let e = &settled_events(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["identities"], &e["valid_votes"]),
        (&json!("orchestrator_no_majority"), &json!(1), &json!(3))
    );

    // 3. Implementer and reviewer share an identity and disagree -> that voter has no vote.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    set_dial(&wf, 100);
    h.implementer.set_route("shared", "m");
    h.agent.set_route(K::Review, "shared", "m");
    push_diff_reviews(&h, doc_major_rounds());
    team_votes(&h, ["accept", "accept", "revise"]);
    settle_reply(&h, "accept", "Shared seats disagreed.");

    common::assert_ended(&adl(&wf, &repo));
    assert_eq!(orchestrator_settle_turns(&h).len(), 1);
    let e = &settled_events(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["identities"], &e["valid_identities"]),
        (&json!("orchestrator_no_majority"), &json!(2), &json!(1))
    );

    // 4. Pinned reviewer vote answered by another model is invalid.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    push_diff_reviews(&h, doc_major_rounds());
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({}));
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Fine."}),
        Some(("reviewer-acct", "wrong-model")),
    );
    settle_reply(&h, "accept", "Wrong model ignored.");

    common::assert_ended(&adl(&wf, &repo));
    let e = &settled_events(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["votes"][2]["valid"]),
        (&json!("orchestrator_no_majority"), &json!(false))
    );
}

/// An invalid Orchestrator answer (unreadable, wrong key `vote`, or missing reason) hands
/// the diff to the person by rule, showing the fixed rule message instead of model text.
#[test]
fn invalid_orchestrator_answer_hands_diff_to_person_by_rule() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    push_diff_reviews(&h, protected_rounds("correctness"));
    team_votes(&h, ["accept", "accept", "accept"]);
    // Wrong key ("vote" instead of "decision") — must fail closed with fixed message.
    chat_reply(
        &h,
        json!({"vote": "accept", "reason": "Secret model text that must not appear."}),
        None,
    );

    let run = adl(&wf, &repo);
    assert_eq!(run["status"], "waiting", "{run}");
    let id = run["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["reason"], "RoundsExhausted", "{task}");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("The settle answer could not be read."),
        "{summary}"
    );
    assert!(
        !summary.contains("Secret model text"),
        "rule refusal must not show model text: {summary}"
    );
    let e = &settled_events(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["decision"], &e["invalid_answer"]),
        (&json!("rule"), &json!("person"), &json!(true))
    );
    assert!(h.forge.performed().is_empty());
}

/// The dial gates each diff accept level (`accept_minor` 50, `accept_major` 70,
/// `accept_protected` 95), and the acceptance gate re-checks the policy fresh at routing
/// time (M2 fix: a dial lowered after settle commit still asks the person).
#[test]
fn dial_gates_each_diff_accept_level_and_rechecks_fresh_at_acceptance() {
    // 1. accept_minor (50): asks at dial 45 (even though doc.accept.review is 45), passes at 50.
    {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 45);
        push_diff_reviews(&h, minor_only_rounds());
        team_votes(&h, ["accept", "accept", "accept"]);
        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        let task = advance_to_task(&wf, id, |t| {
            t["kind"] == "acceptance"
                && t["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("review.settle.diff.accept_minor"))
        });
        assert!(
            task["reason"]
                .as_str()
                .unwrap()
                .contains("review.settle.diff.accept_minor, at level 50"),
            "{task}"
        );
        assert_eq!(settled_events(&h)[0]["needs_person"], true);
    }
    {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 50);
        push_diff_reviews(&h, minor_only_rounds());
        team_votes(&h, ["accept", "accept", "accept"]);
        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        // Should self-accept diff_review and pause next on push (level 60).
        let task = pending_task(&wf, id);
        assert_eq!(task["action_key"], "effect:git.push", "{task}");
        let routed = h.events_of("ORC.ACCEPTANCE.ROUTED");
        let last = routed.last().unwrap();
        assert_eq!(
            (&last["action"], &last["threshold"], &last["decision"]),
            (
                &json!("review.settle.diff.accept_minor"),
                &json!(50),
                &json!("self_accept"),
            )
        );
    }

    // 2. accept_major (70): asks at dial 65, self-accepts at dial 70.
    {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 65);
        push_diff_reviews(&h, doc_major_rounds());
        team_votes(&h, ["accept", "accept", "accept"]);
        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        let task = pending_task(&wf, id);
        assert_eq!(task["kind"], "acceptance", "{task}");
        assert!(
            task["reason"]
                .as_str()
                .unwrap()
                .contains("review.settle.diff.accept_major, at level 70"),
            "{task}"
        );
    }
    {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 70);
        push_diff_reviews(&h, doc_major_rounds());
        team_votes(&h, ["accept", "accept", "accept"]);
        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        // Push (60) and PR (65) self-approve at 70; merge (95) asks next.
        let task = pending_task(&wf, id);
        assert_eq!(task["action_key"], "effect:forge.pr.merge", "{task}");
        let routed = h.events_of("ORC.ACCEPTANCE.ROUTED");
        let last = routed.last().unwrap();
        assert_eq!(
            (&last["action"], &last["threshold"], &last["decision"]),
            (
                &json!("review.settle.diff.accept_major"),
                &json!(70),
                &json!("self_accept"),
            )
        );
    }

    // 3. accept_protected (95): asks at dial 90 (above plan's 90!), self-accepts at dial 95.
    {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 90);
        push_diff_reviews(&h, protected_rounds("security"));
        team_votes(&h, ["accept", "accept", "accept"]);
        settle_reply(&h, "accept", "Compensating control exists.");
        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        let task = pending_task(&wf, id);
        assert_eq!(task["kind"], "acceptance", "{task}");
        assert!(
            task["reason"]
                .as_str()
                .unwrap()
                .contains("review.settle.diff.accept_protected, at level 95"),
            "{task}"
        );
    }
    {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 95);
        push_diff_reviews(&h, protected_rounds("security"));
        team_votes(&h, ["accept", "accept", "accept"]);
        settle_reply(&h, "accept", "Compensating control exists.");
        let run = adl(&wf, &repo);
        common::assert_ended(&run);
        let routed = h.events_of("ORC.ACCEPTANCE.ROUTED");
        let last = routed.last().unwrap();
        assert_eq!(
            (&last["action"], &last["threshold"], &last["decision"]),
            (
                &json!("review.settle.diff.accept_protected"),
                &json!(95),
                &json!("self_accept"),
            )
        );
    }

    // 4. Fresh check at acceptance gate (M2): dial is 95 at settle commit, lowered to 60
    // before routing; recovery re-checks fresh and asks the person naming level 95.
    let (h, repo) = Harness::new().with_git();
    let id = {
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 95);
        push_diff_reviews(&h, protected_rounds("correctness"));
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: "approve".into(),
                issues: vec![],
            },
        );
        team_votes(&h, ["accept", "accept", "accept"]);
        settle_reply(&h, "accept", "Edge case covered.");
        h.faults.arm("engine.diff_settle.after_commit", 1);
        let err = wf
            .workflow_start(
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
            .unwrap_err();
        assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
        assert_eq!(
            settled_events(&h)[0]["needs_person"],
            false,
            "within the dial at settle time"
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
            .contains("review.settle.diff.accept_protected, at level 95"),
        "{task}"
    );
    assert_eq!(
        settled_events(&h).len(),
        1,
        "recovery must not re-run settle or emit a duplicate event"
    );
    let routed = h.events_of("ORC.ACCEPTANCE.ROUTED");
    let last = routed.last().unwrap();
    assert_eq!(
        (&last["action"], &last["threshold"], &last["decision"]),
        (
            &json!("review.settle.diff.accept_protected"),
            &json!(95),
            &json!("route_human"),
        )
    );
    let audit = h.events_of("DECISION.AUDIT.MADE");
    assert!(
        audit.iter().any(|e| e
            .to_string()
            .contains("review.settle.diff.accept_protected")),
        "{audit:?}"
    );

    // Sending that gated accept back keeps the open review issues + the person's feedback.
    set_dial(&wf, 100);
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Fix the overflow before merging."}),
    );
    common::assert_ended(&status(&wf, &id));
    let fix_calls = fixes(&h);
    assert_eq!(fix_calls.len(), 3);
    let diag = fix_calls[2].diagnosis.as_ref().unwrap();
    assert_eq!(diag["issues"][0]["id"], "PROT_2");
    assert_eq!(diag["personFeedback"], "Fix the overflow before merging.");
}

/// The single extra revision round stays limited across a daemon restart, and approving a
/// dial-gated revise grants exactly that one round inside the same budget.
#[test]
fn extra_revision_round_stays_limited_across_restart_and_gated_revise() {
    // 1. Majority grants the 1 extra round at dial 100; fault right after commit, reopen
    // Workflows (simulating a daemon restart), and verify the next settle refuses `revise`.
    let (h, repo) = Harness::new().with_git();
    let id = {
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 100);
        let mut rounds = doc_major_rounds();
        rounds.push((
            "request_changes",
            vec![issue_of(
                "DOCS_3",
                "major",
                "documentation",
                "Still missing docs after the extra round.",
            )],
        ));
        push_diff_reviews(&h, rounds);
        // Round 2 settle: majority grants the 1 extra round.
        team_votes(&h, ["revise", "revise", "revise"]);
        // Round 3 settle (after restart): revise is no longer allowed; all votes + Orchestrator
        // attempt `revise` and must be refused by rule with the fixed message.
        team_votes(&h, ["revise", "revise", "revise"]);
        settle_reply(&h, "revise", "Model wants another round.");

        h.faults.arm("engine.diff_settle.after_commit", 1);
        let err = wf
            .workflow_start(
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
            .unwrap_err();
        assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
        let wfs = wf.workflow_list(json!({})).unwrap();
        wfs["workflows"][0]["workflow_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // Simulate daemon restart on the same SQLite directory.
    let wf = h.open();
    wf.recover().unwrap();
    let st = status(&wf, &id);
    assert_eq!(st["status"], "waiting", "{st}");
    assert_eq!(
        fixes(&h).len(),
        3,
        "exactly one extra fix round across restart"
    );

    let task = pending_task(&wf, &id);
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["reason"], "RoundsExhausted", "{task}");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("No more revision rounds are allowed."),
        "{summary}"
    );
    assert!(
        !summary.contains("Model wants another round"),
        "refused revise must show fixed message: {summary}"
    );

    let events = settled_events(&h);
    assert_eq!(events.len(), 2);
    assert_eq!(
        (
            &events[0]["decision"],
            &events[0]["extra_rounds_used"],
            &events[0]["revise_allowed"]
        ),
        (&json!("revise"), &json!(0), &json!(true))
    );
    assert_eq!(
        (
            &events[1]["decision"],
            &events[1]["decided_by"],
            &events[1]["invalid_answer"],
            &events[1]["extra_rounds_used"],
            &events[1]["revise_allowed"],
            &events[1]["valid_votes"],
        ),
        (
            &json!("person"),
            &json!("rule"),
            &json!(true),
            &json!(1),
            &json!(false),
            &json!(0),
        )
    );
    let orch = orchestrator_settle_turns(&h);
    assert_eq!(orch.len(), 1);
    assert!(
        !orch[0].prompt.contains("\"revise\""),
        "revise option omitted after extra round spent"
    );

    // 2. Dial-gated revise (dial 20 < 30): approving grants exactly that one round inside
    // the same budget, carrying open issues and the person's note.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 20);
    let mut rounds = doc_major_rounds();
    rounds.push((
        "request_changes",
        vec![issue_of(
            "DOCS_3",
            "major",
            "documentation",
            "Still missing docs after gated revise.",
        )],
    ));
    push_diff_reviews(&h, rounds);
    team_votes(&h, ["revise", "revise", "revise"]);
    team_votes(&h, ["person", "person", "accept"]);

    let run = adl(&wf, &repo);
    let id = run["workflow_id"].as_str().unwrap();
    let task = advance_to_task(&wf, id, |t| t["reason"] == "RoundsExhausted");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("chose one more revision round"),
        "{summary}"
    );
    assert!(
        summary.contains("Your automation level asks you first"),
        "{summary}"
    );
    assert_eq!(
        fixes(&h).len(),
        2,
        "no extra round before the person approves"
    );

    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "One more try on the docs."}),
    );
    let next_task = advance_to_task(&wf, id, |t| t["reason"] == "RoundsExhausted");
    assert_eq!(next_task["kind"], "escalation", "{next_task}");
    let fix_calls = fixes(&h);
    assert_eq!(fix_calls.len(), 3, "exactly one extra round granted");
    let diag = fix_calls[2].diagnosis.as_ref().unwrap();
    assert_eq!(diag["issues"][0]["id"], "DOCS_2");
    assert_eq!(diag["personFeedback"], "One more try on the docs.");

    let events = settled_events(&h);
    assert_eq!(events.len(), 2);
    assert_eq!(
        (
            &events[1]["extra_rounds_used"],
            &events[1]["revise_allowed"]
        ),
        (&json!(1), &json!(false))
    );
}

/// Fail-closed: an implementer turn with no recorded model gives no route (so that seat
/// casts no valid vote and counts like a dissent), and an unknown category (`other`) or
/// malformed `red_flag` / unknown objection fails closed.
#[test]
fn fail_closed_on_missing_model_other_category_and_malformed_vote() {
    // 1. Implementer has no recorded model -> author seat is invalid; the two remaining seats
    // must agree to form a majority, and if they split the Orchestrator decides.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    set_dial(&wf, 100);
    h.implementer.set_route_without_model("impl-nomodel");
    h.agent
        .set_route(K::Review, "reviewer-acct", "reviewer-model");
    push_diff_reviews(&h, doc_major_rounds());
    // Author gets no chat turn; only orchestrator and reviewer-1 vote, and they split.
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(&h, "revise", "Not yet.", json!({}));
    settle_reply(&h, "accept", "Orchestrator breaks the split.");

    common::assert_ended(&adl(&wf, &repo));
    assert_eq!(vote_turns(&h).len(), 2, "no vote turn for unrouted author");
    let e = &settled_events(&h)[0];
    assert_eq!(
        (
            &e["decided_by"],
            &e["members"],
            &e["valid_votes"],
            &e["votes"][1]["valid"],
        ),
        (
            &json!("orchestrator_no_majority"),
            &json!(3),
            &json!(2),
            &json!(false),
        )
    );

    // 2. Category `other` is protected (fail closed) -> review red flag -> Orchestrator
    // decides, gated at `review.settle.diff.accept_protected` (95).
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 90);
    push_diff_reviews(&h, protected_rounds("other"));
    team_votes(&h, ["accept", "accept", "accept"]);
    settle_reply(&h, "accept", "Other category issue accepted.");

    let run = adl(&wf, &repo);
    let id = run["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "acceptance", "{task}");
    assert!(
        task["reason"]
            .as_str()
            .unwrap()
            .contains("review.settle.diff.accept_protected, at level 95"),
        "{task}"
    );
    let e = &settled_events(&h)[0];
    assert_eq!(
        (&e["decided_by"], &e["risk"], &e["review_red_flag"]),
        (
            &json!("orchestrator_red_flag"),
            &json!("protected"),
            &json!(true)
        )
    );

    // 3. Malformed `red_flag` (non-boolean) or unknown objection id -> vote is invalid and
    // raises no red flag; breaks majority -> Orchestrator decides.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    distinct_accounts(&h);
    set_dial(&wf, 100);
    push_diff_reviews(&h, doc_major_rounds());
    vote_reply(&h, "accept", "Fine.", json!({}));
    vote_reply(
        &h,
        "accept",
        "Fine.",
        json!({"red_flag": "yes", "objections": ["DOCS_2"]}),
    );
    vote_reply(
        &h,
        "accept",
        "Fine.",
        json!({"red_flag": true, "objections": ["NO_SUCH_ISSUE"]}),
    );
    settle_reply(&h, "accept", "Orchestrator decides.");

    common::assert_ended(&adl(&wf, &repo));
    let e = &settled_events(&h)[0];
    assert_eq!(
        (
            &e["decided_by"],
            &e["valid_votes"],
            &e["votes"][1]["valid"],
            &e["votes"][2]["valid"],
            &e["red_flag_slots"],
        ),
        (
            &json!("orchestrator_no_majority"),
            &json!(1),
            &json!(false),
            &json!(false),
            &json!([]),
        )
    );
}
