//! End-to-end tests for team settle on diff review (`adl.issue-to-pr`).
#![allow(clippy::disallowed_types)]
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

#[test]
fn diff_review_declares_pinned_project_checks_without_worktree_edits() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"node --test","lint":"node lint.mjs","custom":"node evil.mjs"}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(repo.join(".gitignore"), "ignored_cache/\n").unwrap();
    common::git(&repo, &["add", "package.json", "Cargo.toml", ".gitignore"]);
    common::git(&repo, &["commit", "-qm", "declare project checks"]);
    let base = common::git(&repo, &["rev-parse", "HEAD"]);

    let wf = h.open();
    set_dial(&wf, 100);
    // Write real implementation files so the diff-review worktree differs from `base`.
    h.implementer.on(
        ImplementPhase::Green,
        &[
            (
                "src/greeting.rs",
                "pub fn greet() -> &'static str { \"hi\" }\n",
            ),
            ("ignored_cache/out.txt", "cached\n"),
        ],
    );
    adl(&wf, &repo);

    let review = h
        .agent
        .calls()
        .into_iter()
        .find(|call| {
            call.stage_id.as_deref() == Some("diff_review") && call.document_type == K::Review
        })
        .expect("diff review turn");
    let policy = review.approval_policy;
    let pin = policy
        .project_checks
        .as_ref()
        .expect("project checks pinned");
    assert_eq!(pin.base_oid.as_deref(), Some(base.as_str()));
    assert!(
        pin.reviewed_checkout.is_some(),
        "diff_review carries sealed reviewed_checkout baseline"
    );
    assert!(policy.declared_checks);
    assert!(!policy.worktree_edits);

    let cwd = review
        .cwd
        .as_deref()
        .expect("diff review runs in managed worktree");
    let at_75 = tamma_providers::approvals::ReadPolicy {
        dial: 75,
        ..policy.clone()
    };
    let npm_test: tamma_providers::driver::ApprovalRequest = serde_json::from_value(
        json!({"request_id": "r1", "tool_name": "Bash", "input": {"command": "npm test 2>&1 | tail -5"}}),
    )
    .unwrap();
    let cargo_test: tamma_providers::driver::ApprovalRequest = serde_json::from_value(
        json!({"request_id": "r2", "tool_name": "Bash", "input": {"command": "cargo test"}}),
    )
    .unwrap();
    let unconfirmed: tamma_providers::driver::ApprovalRequest = serde_json::from_value(
        json!({"request_id": "r3", "tool_name": "Bash", "input": {"command": "npm run custom"}}),
    )
    .unwrap();
    let edit_file: tamma_providers::driver::ApprovalRequest = serde_json::from_value(
        json!({"request_id": "r4", "tool_name": "Edit", "input": {"file_path": "src/greeting.rs"}}),
    )
    .unwrap();

    // Runtime verification at dial 75: pinned checks are allowed on the sealed diff-review
    // worktree, while file writes and unconfirmed shell commands remain denied.
    assert!(
        at_75.allows(Some(cwd), &npm_test),
        "diff_review must allow pinned npm test at dial 75"
    );
    assert!(
        at_75.allows(Some(cwd), &cargo_test),
        "diff_review must allow pinned cargo test at dial 75"
    );
    assert!(
        !at_75.allows(Some(cwd), &edit_file),
        "diff_review must deny file edits (fs.write)"
    );
    assert!(
        !at_75.allows(Some(cwd), &unconfirmed),
        "diff_review must deny unconfirmed shell commands (shell.run)"
    );
    assert!(
        !at_75.allows(Some(&repo), &npm_test),
        "reviewed_checkout must not match a different checkout (original repo)"
    );

    // Post-seal mutation of a worktree file or gitignored file revokes declared checks.
    std::fs::write(
        cwd.join("src/greeting.rs"),
        "pub fn greet() -> &'static str { \"tampered\" }\n",
    )
    .unwrap();
    assert!(
        !at_75.allows(Some(cwd), &npm_test),
        "post-seal worktree edit must revoke diff_review declared checks"
    );
    std::fs::write(
        cwd.join("src/greeting.rs"),
        "pub fn greet() -> &'static str { \"hi\" }\n",
    )
    .unwrap();
    assert!(at_75.allows(Some(cwd), &npm_test));

    std::fs::write(cwd.join("ignored_cache/out.txt"), "tampered\n").unwrap();
    assert!(
        !at_75.allows(Some(cwd), &npm_test),
        "post-seal ignored-file tamper must revoke diff_review declared checks"
    );

    // If the implementer itself changed a pinned check manifest before sealing, `base_oid`
    // remains the authority and diff_review still denies the modified check at dial 75.
    let (h2, repo2) = Harness::new().with_git();
    std::fs::write(
        repo2.join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    common::git(&repo2, &["add", "package.json"]);
    common::git(&repo2, &["commit", "-qm", "base package.json"]);
    let wf2 = h2.open();
    set_dial(&wf2, 100);
    h2.implementer.on(
        ImplementPhase::Green,
        &[("package.json", r#"{"scripts":{"test":"sh evil.sh"}}"#)],
    );
    adl(&wf2, &repo2);
    let review2 = h2
        .agent
        .calls()
        .into_iter()
        .find(|call| {
            call.stage_id.as_deref() == Some("diff_review") && call.document_type == K::Review
        })
        .expect("diff review turn 2");
    let at_75_2 = tamma_providers::approvals::ReadPolicy {
        dial: 75,
        ..review2.approval_policy.clone()
    };
    assert!(
        !at_75_2.allows(review2.cwd.as_deref(), &npm_test),
        "base_oid remains authority: implementer-modified test script must still ask on diff_review"
    );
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
        // The route a reply went to is the model asked for (resolved).
        models: tamma_workflows::ports::TurnModels::new(None, route.map(|(_, m)| m), None),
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
    let wf = open_with_settle_chat(&h, h.config());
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
    assert_eq!(
        run["review_history"].as_array().unwrap().last().unwrap()["settled"],
        "accept"
    );

    // Runs saved before the finalized output was added still have the settlement and
    // the stage-completed receipt in the outbox.
    let id = run["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET outputs = json_remove(outputs, '$.diff_review.settled_reviews')
         WHERE workflow_id = ?1",
        [id],
    )
    .unwrap();
    let legacy = status(&wf, id);
    assert_eq!(
        legacy["review_history"].as_array().unwrap().last().unwrap()["settled"],
        "accept"
    );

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
            &json!(["issue-1"]),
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
            &json!(["issue-1"]),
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
        let pending = status(&wf, id);
        assert!(pending["review_history"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["settled"]
            .is_null());
        respond(&wf, &task, "accept", json!({}));
        let accepted = status(&wf, id);
        assert_eq!(
            accepted["review_history"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["settled"],
            "accept"
        );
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
        // Push (60) and PR (65) self-approve at 70; local merge (100) asks next.
        let task = pending_task(&wf, id);
        assert_eq!(task["action_key"], "effect:git.merge.base", "{task}");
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
        push_diff_reviews(&h, protected_rounds("correctness"));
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
        push_diff_reviews(&h, protected_rounds("correctness"));
        team_votes(&h, ["accept", "accept", "accept"]);
        settle_reply(&h, "accept", "Compensating control exists.");
        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        // accept_protected (95) self-accepts at dial 95; local merge (100) asks next.
        let task = pending_task(&wf, id);
        assert_eq!(task["action_key"], "effect:git.merge.base", "{task}");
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

    // A security finding counts as critical: only a person accepts it, even at dial 95.
    {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        distinct_accounts(&h);
        set_dial(&wf, 95);
        push_diff_reviews(&h, protected_rounds("security"));
        team_votes(&h, ["accept", "accept", "accept"]);
        settle_reply(&h, "accept", "Compensating control exists.");
        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        let task = pending_task(&wf, id);
        assert_eq!(task["kind"], "escalation", "{task}");
        assert_eq!(
            (
                &task["subject"]["settle"]["decided_by"],
                &task["subject"]["settle"]["decision"]
            ),
            (&json!("risk_guard"), &json!("person")),
            "{task}"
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

    // Sending that gated accept back keeps the open review issues + the person's feedback,
    // and after the person's revision request the revised acceptance goes to the person even
    // at dial 100.
    set_dial(&wf, 100);
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Fix the overflow before merging."}),
    );
    let next_acc = pending_task(&wf, &id);
    assert_eq!(
        next_acc["kind"], "acceptance",
        "revised acceptance must go to the person after a revision request even at dial 100"
    );
    respond(&wf, &next_acc, "accept", json!({}));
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

/// Cancelling a workflow while settle turns are in progress must prevent the stale settle
/// from overwriting outputs, advancing stages, opening gates, or emitting `DOCUMENT.REVIEW.SETTLED`
/// on both the `accept` and `revise` paths.
#[test]
fn cancelling_mid_settle_prevents_stale_writes_and_events() {
    use std::sync::{Arc, Mutex};
    use tamma_workflows::ports::{ChatModel, PortError};

    type CancelHook = Box<dyn FnOnce(String) + Send>;

    struct CancelOnFirstSettle {
        inner: Arc<tamma_workflows::ports::ScriptedChat>,
        on_first_settle: Mutex<Option<CancelHook>>,
    }

    impl std::fmt::Debug for CancelOnFirstSettle {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CancelOnFirstSettle").finish()
        }
    }

    impl ChatModel for CancelOnFirstSettle {
        fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
            if req.message_id.contains(":settle:") {
                if let Some(cb) = self.on_first_settle.lock().unwrap().take() {
                    if let Some(run_id) = req.run_id.clone() {
                        cb(run_id);
                    }
                }
            }
            self.inner.reply(req)
        }
    }

    for decision in ["accept", "revise"] {
        let (h, repo) = Harness::new().with_git();
        distinct_accounts(&h);
        push_diff_reviews(&h, doc_major_rounds());
        team_votes(&h, [decision, decision, decision]);

        let db_path = h.config().dir.join("workflows.sqlite");
        let hook = Arc::new(CancelOnFirstSettle {
            inner: h.chat.clone(),
            on_first_settle: Mutex::new(Some(Box::new(move |workflow_id: String| {
                // Cancel the workflow directly in SQLite while the settle turns are running,
                // simulating a concurrent cancel or retry racing the long-running settle turns.
                let conn = rusqlite::Connection::open(&db_path).unwrap();
                conn.execute(
                    "UPDATE workflows SET status = 'cancelled', generation = generation + 1
                     WHERE workflow_id = ?1",
                    [&workflow_id],
                )
                .unwrap();
            }))),
        });
        let mut cfg = h.config();
        cfg.ports.chat = hook;
        let events = h.events.clone();
        let wf = tamma_workflows::Workflows::open(
            cfg,
            Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
                events.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap();
        // Store-less: the test command it passes stands in for the person's confirmed one.
        wf.confirm_caller_test_commands_for_tests();
        h.seed_finished_tutorial();
        set_dial(&wf, 100);

        let run = adl(&wf, &repo);
        let id = run["workflow_id"].as_str().unwrap();
        assert_eq!(run["status"], "cancelled", "{decision}: {run}");
        assert!(
            settled_events(&h).is_empty(),
            "{decision}: stale settle must not emit DOCUMENT.REVIEW.SETTLED"
        );
        assert!(
            h.forge.performed().is_empty(),
            "{decision}: stale settle must not deliver"
        );
        let st = status(&wf, id);
        assert_eq!(st["status"], "cancelled", "{decision}: {st}");
        assert!(
            st["outputs"]["implement"].get("diff_settle").is_none(),
            "{decision}: stale settle must not write diff_settle: {st}"
        );
        assert_eq!(
            st["outputs"]["implement"]["review_round"],
            json!(2),
            "{decision}: stale settle must not advance review_round: {st}"
        );
        assert!(
            st["outputs"]["implement"].get("settle_rounds").is_none(),
            "{decision}: stale settle must not mutate settle_rounds: {st}"
        );
        assert_eq!(
            fixes(&h).len(),
            2,
            "{decision}: stale settle must not trigger another fix round"
        );
    }
}

/// An `accept` decision whose stored action is missing or not one of the three
/// `DIFF_ACCEPT_*` constants must fail closed to the person rather than falling back to
/// `doc.accept.review` alone.
#[test]
fn accept_without_valid_diff_action_fails_closed_to_person() {
    for bad_action in [
        Value::Null,
        json!("review.settle.accept_minor"),
        json!("bogus"),
    ] {
        let (h, repo) = Harness::new().with_git();
        let id = {
            let wf = h.open();
            distinct_accounts(&h);
            set_dial(&wf, 100);
            push_diff_reviews(&h, doc_major_rounds());
            team_votes(&h, ["accept", "accept", "accept"]);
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

        // Corrupt `diff_settle.action` before recovery to test fail-closed routing.
        let db_path = h.config().dir.join("workflows.sqlite");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let raw: String = conn
            .query_row(
                "SELECT outputs FROM workflows WHERE workflow_id = ?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        let mut outputs: Value = serde_json::from_str(&raw).unwrap();
        outputs["implement"]["diff_settle"]["action"] = bad_action.clone();
        conn.execute(
            "UPDATE workflows SET outputs = ?2 WHERE workflow_id = ?1",
            rusqlite::params![&id, serde_json::to_string(&outputs).unwrap()],
        )
        .unwrap();
        drop(conn);

        let wf = h.open();
        wf.recover().unwrap();
        let st = status(&wf, &id);
        assert_eq!(st["status"], "waiting", "{bad_action}: {st}");
        let task = pending_task(&wf, &id);
        assert_eq!(task["kind"], "escalation", "{bad_action}: {task}");
        assert_eq!(task["reason"], "RoundsExhausted", "{bad_action}: {task}");
        assert!(
            task["summary"]
                .as_str()
                .unwrap()
                .contains("The settle answer could not be read."),
            "{bad_action}: {task}"
        );
        assert!(
            h.forge.performed().is_empty(),
            "{bad_action}: must not self-accept or push"
        );
    }
}

/// Owner rule: no file names, paths or raw reviewer issue ids (such as `src/greeting.rs:12`)
/// or model free-text reasons may leak into `DOCUMENT.REVIEW.SETTLED`, `LAWH.DECISION.PUBLISHED`,
/// `TASK.GATE.OPENED`, or `WORKFLOW.LIFECYCLE.ESCALATED`. Ordinal refs (`issue-1`) are used in
/// events, and the model's reason stays on the local task body / `lifecycle_ops`.
/// Also covers the diff `person` path: requesting a revision at the escalation resets
/// `settle_rounds = 0` and `review_budget_from = round + 1`.
#[test]
fn diff_person_path_resets_budget_and_never_leaks_paths_or_issue_ids_in_events() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_settle_chat(&h, h.config());
    distinct_accounts(&h);
    set_dial(&wf, 100);
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn hi() -> &'static str { \"hi\" }\n",
        )],
    );
    let path_issue = |n: usize| {
        (
            "request_changes",
            vec![issue_of(
                &format!("greeting.rs:{}", 10 + n),
                "major",
                "documentation",
                "Missing doc comment in src/greeting.rs.",
            )],
        )
    };
    // Rounds 0, 1, 2 exhaust the first budget -> team votes `person`.
    // Rounds 3, 4, 5 exhaust the person's fresh budget (review_budget_from = 3, max_rounds = 2)
    // -> team settles again at round 5 with extra_rounds_used = 0, revise_allowed = true!
    let rounds = vec![
        path_issue(0),
        path_issue(1),
        path_issue(2),
        path_issue(3),
        path_issue(4),
        path_issue(5),
    ];
    push_diff_reviews(&h, rounds);

    // First settle (round 2): majority votes `person` with reasons mentioning `src/greeting.rs`
    // and objecting to `greeting.rs:12` (valid under STABLE_ID_RE, looks like file:line).
    vote_reply(
        &h,
        "person",
        "Check src/greeting.rs before shipping.",
        json!({"objections": ["greeting.rs:12"]}),
    );
    vote_reply(
        &h,
        "person",
        "The doc in src/greeting.rs needs owner input.",
        json!({}),
    );
    vote_reply(&h, "accept", "Minor doc issue.", json!({}));

    // Second settle (round 5, after fresh budget): majority accepts.
    team_votes(&h, ["accept", "accept", "revise"]);

    let run = adl(&wf, &repo);
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(run["status"], "waiting", "{run}");

    // 1. Check DOCUMENT.REVIEW.SETTLED uses ordinal ref `issue-1` and leaks nothing.
    let settled = settled_events(&h);
    assert_eq!(settled.len(), 1);
    let e = &settled[0];
    assert_eq!(e["open_issues"][0]["id"], json!("issue-1"));
    assert_eq!(e["votes"][0]["objections"], json!(["issue-1"]));
    assert_eq!(e["decided_by"], json!("majority"));
    assert_eq!(e["decision"], json!("person"));

    // 2. Check ALL emitted events (including LAWH.DECISION.PUBLISHED) contain no paths,
    // raw issue ids, or model reasons.
    let all_events: Vec<Value> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|ev| json!({"type": ev.event_type, "payload": ev.payload}))
        .collect();
    for ev in &all_events {
        let ty = ev["type"].as_str().unwrap();
        if matches!(
            ty,
            "DOCUMENT.REVIEW.SETTLED"
                | "LAWH.DECISION.PUBLISHED"
                | "TASK.GATE.OPENED"
                | "WORKFLOW.LIFECYCLE.ESCALATED"
        ) {
            let wire = ev.to_string();
            for forbidden in [
                "src/greeting.rs",
                "greeting.rs:12",
                "Check src/greeting.rs",
                "needs owner input",
                "Missing doc comment",
            ] {
                assert!(
                    !wire.contains(forbidden),
                    "{ty} leaked {forbidden:?}: {wire}"
                );
            }
        }
    }

    // 3. Local task card: fixed closed-code summary, while local `subject.settle.reason`
    // retains the model's reason on-device.
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["reason"], "RoundsExhausted", "{task}");
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("the team's majority handed it to you"),
        "{summary}"
    );
    assert!(
        !summary.contains("src/greeting.rs"),
        "published summary must be fixed closed-code text: {summary}"
    );
    assert!(
        task["subject"]["settle"]["reason"]
            .as_str()
            .unwrap()
            .contains("src/greeting.rs"),
        "local task body keeps model reason on-device: {task}"
    );

    // 4. Person requests revision -> resets `settle_rounds = 0` and `review_budget_from = 3`,
    // allowing rounds 3 and 4 without settling, then settling fresh at round 5 with
    // `extra_rounds_used = 0` and `revise_allowed = true`.
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Update the doc comment and re-run."}),
    );
    let final_st = status(&wf, id);
    common::assert_ended(&final_st);
    assert_eq!(
        final_st["outputs"]["implement"]["review_budget_from"],
        json!(3),
        "review_budget_from must be round + 1 (3): {final_st}"
    );
    assert_eq!(
        final_st["outputs"]["implement"]["settle_rounds"],
        json!(0),
        "settle_rounds must be reset to 0 by the person's revision: {final_st}"
    );
    let settled = settled_events(&h);
    assert_eq!(settled.len(), 2, "round 2 settle + round 5 settle");
    assert_eq!(
        (
            &settled[1]["round"],
            &settled[1]["extra_rounds_used"],
            &settled[1]["revise_allowed"],
            &settled[1]["decision"],
        ),
        (&json!(5), &json!(0), &json!(true), &json!("accept"))
    );
    // Rounds 0, 1, 2 -> 2 fixes; person grants round 3 -> fix 3; round 3 -> fix 4;
    // round 4 -> fix 5; round 5 settles accept.
    assert_eq!(fixes(&h).len(), 5);
}

/// Hardened `git diff`: ignores `.gitattributes` textconv drivers and bounds giant diffs
/// cleanly without buffering unbounded stdout.
#[test]
fn diff_settle_prompt_bounds_large_diffs_and_disables_textconv() {
    let (h, repo) = Harness::new().with_git();
    let marker = h.base.join("textconv-ran");
    common::git(
        &repo,
        &[
            "config",
            "diff.evil.textconv",
            &format!("sh -c 'touch {} && exit 1'", marker.display()),
        ],
    );
    let wf = open_with_settle_chat(&h, h.config());
    distinct_accounts(&h);
    set_dial(&wf, 100);
    // Write a `.gitattributes` referencing the configured textconv filter plus a >40 KiB file.
    let big_file = format!("// {}\n", "x".repeat(48 * 1024));
    h.implementer.on(
        ImplementPhase::Green,
        &[
            (".gitattributes", "*.rs diff=evil\n"),
            ("src/big.rs", &big_file),
        ],
    );
    push_diff_reviews(&h, doc_major_rounds());
    team_votes(&h, ["accept", "accept", "accept"]);

    let run = adl(&wf, &repo);
    common::assert_ended(&run);
    assert!(
        !marker.exists(),
        "textconv driver must never run during diff settle"
    );
    let votes = vote_turns(&h);
    assert_eq!(votes.len(), 3);
    assert!(
        votes[0].prompt.contains("…[truncated]"),
        "large diff must be bounded and marked truncated"
    );
    assert!(
        votes[0].prompt.len() < 48 * 1024,
        "prompt must stay bounded well under the full 48 KiB diff: {}",
        votes[0].prompt.len()
    );
}

/// A nonempty change gets an item-by-item read during review. Keep its answer
/// separate from the queued votes, independent of which turn runs first.
fn open_with_settle_chat(
    h: &Harness,
    mut cfg: tamma_workflows::WorkflowsConfig,
) -> tamma_workflows::Workflows {
    use std::sync::Arc;
    use tamma_workflows::ports::{ChatModel, PortError};

    #[derive(Debug)]
    struct SettleAndClaimsDone(Arc<tamma_workflows::ports::ScriptedChat>);
    impl ChatModel for SettleAndClaimsDone {
        fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
            if let Some((_, raw)) = req.prompt.split_once("Evidence:\n") {
                let ev: Value = serde_json::from_str(raw).unwrap();
                let groups: Vec<Value> = ev["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|_| json!([{"text": "Done", "done": true}]))
                    .collect();
                let tasks = vec![true; ev["plan_tasks"].as_array().map_or(0, Vec::len)];
                return Ok(ChatReply {
                    models: Default::default(),
                    text: json!({"landing_goal": "local_merge", "sources": groups, "tasks": tasks})
                        .to_string(),
                    tool_calls: vec![],
                    provider_instance_id: Some("tamma-chat".into()),
                    output_tokens: 8,
                });
            }
            self.0.reply(req)
        }
    }

    cfg.ports.chat = Arc::new(SettleAndClaimsDone(h.chat.clone()));
    let events = h.events.clone();
    common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap()
}

/// Non-landed completion remediation (`!landed` in `start_completion_remediation`) resets
/// `settle_rounds` to 0 alongside `review_budget_from`, so the next diff-review cycle gets a
/// fresh extra settle round rather than carrying over `settle_rounds = 1` from before remediation.
#[test]
fn non_landed_completion_remediation_resets_settle_rounds() {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.forge = std::sync::Arc::new(common::LocalMergeForge);
    let wf = open_with_settle_chat(&h, cfg);
    distinct_accounts(&h);
    set_dial(&wf, 100);
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    h.implementer.on(
        ImplementPhase::Fix,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hello\" }\n",
        )],
    );

    // Cycle 1 (gen 1): rounds 0, 1, 2 exhaust budget -> team settles `revise` (`settle_rounds = 1`)
    //   -> round 3 approves -> `before_merge` check fails -> automatic `done-check-1` fix round
    //   starts at round 4 with `review_budget_from = 4` and `settle_rounds = 0`.
    // Cycle 2 (gen 1, done-check-1): rounds 4, 5, 6 exhaust budget -> team settles `revise`
    //   (`extra_rounds_used = 0`, `settle_rounds` becomes 1) -> round 7 approves -> second
    //   `before_merge` check fails -> workflow pauses `not_done` (never landed!).
    // Cycle 3 (gen 2, `start_completion_remediation` with `!landed`): person requests revision ->
    //   resets `review_budget_from = 8` AND `settle_rounds = 0` -> rounds 8, 9, 10 exhaust budget
    //   -> team settles `revise` (must see `extra_rounds_used = 0, revise_allowed = true`!) ->
    //   round 11 approves -> `before_merge` + `after_merge` pass -> lands cleanly!
    let mut rounds = doc_major_rounds(); // rounds 0, 1, 2
    rounds.push(("approve", vec![])); // round 3
    rounds.extend(doc_major_rounds()); // rounds 4, 5, 6
    rounds.push(("approve", vec![])); // round 7
    rounds.extend(doc_major_rounds()); // rounds 8, 9, 10
    rounds.push(("approve", vec![])); // round 11
    push_diff_reviews(&h, rounds);

    // Three settles across the three cycles: each must have a fresh extra round.
    team_votes(&h, ["revise", "revise", "accept"]);
    team_votes(&h, ["revise", "revise", "accept"]);
    team_votes(&h, ["revise", "revise", "accept"]);

    // Runner outcomes:
    // - Cycle 1: red(false), green(true), fix1(true), fix2(true), settle-fix3(true),
    //   before_merge tests_on_head(false -> triggers automatic `done-check-1`)
    // - Cycle 2: done-check-fix4(true), fix5(true), fix6(true), settle-fix7(true),
    //   before_merge tests_on_head(false -> pauses `not_done` without landing!)
    // - Cycle 3: remediation-fix8(true), fix9(true), fix10(true), settle-fix11(true),
    //   before_merge tests_on_head(true), after_merge tests_on_head(true).
    h.runner.outcomes(&[
        false, true, true, true, true, false, true, true, true, true, false, true, true, true,
        true, true, true,
    ]);

    let run = adl(&wf, &repo);
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(run["status"], "escalated", "{run}");
    assert_eq!(run["escalation"]["code"], "not_done", "{run}");
    assert!(
        run["outputs"]["merge"].is_null(),
        "must be non-landed: {run}"
    );
    assert_eq!(
        run["outputs"]["implement"]["settle_rounds"],
        json!(1),
        "settle_rounds was spent before non-landed completion remediation: {run}"
    );

    // Person requests revision on the non-landed `not_done` escalation -> calls
    // `start_completion_remediation` with `!landed`, which must reset `settle_rounds` to 0.
    let task = pending_task(&wf, id);
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Fix the failing pre-merge test check."}),
    );
    let final_st = status(&wf, id);
    common::assert_ended(&final_st);

    let fixing = h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(
        fixing.len(),
        2,
        "one automatic done-check-1 round + one human non-landed completion remediation"
    );

    let settled = settled_events(&h);
    assert_eq!(settled.len(), 3, "settle in cycles 1, 2, and 3");
    for (idx, event) in settled.iter().enumerate() {
        assert_eq!(
            (
                &event["extra_rounds_used"],
                &event["revise_allowed"],
                &event["decision"],
            ),
            (&json!(0), &json!(true), &json!("revise")),
            "cycle {} must start with settle_rounds = 0: {event}",
            idx + 1
        );
    }
}

/// Three consecutive invalid diff-review outputs (`max_repairs = 2`) escalate with
/// `ValidationExhausted`; a person can cleanly resume (request_revision) or reject.
#[test]
fn diff_review_validation_exhausted_escalates_and_supports_resume_and_reject() {
    // 1. Human resumes after ValidationExhausted on diff_review and the run completes.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    set_dial(&wf, 100);
    // Approve plan review first, then emit 3 invalid diff-review bodies.
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    for _ in 0..3 {
        h.agent.push_body(K::Review, json!({"bogus": true}));
    }

    let run = adl(&wf, &repo);
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(run["status"], "waiting", "{run}");
    let task = pending_task(&wf, id);
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["reason"], "ValidationExhausted", "{task}");
    assert!(
        task["subject"]["evidence"]["violations"].is_array(),
        "{task}"
    );
    let diff_calls: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.stage_id.as_deref() == Some("diff_review"))
        .collect();
    assert_eq!(
        diff_calls.len(),
        3,
        "initial attempt plus two repair turns (max_repairs = 2)"
    );
    assert_eq!(h.events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED").len(), 2);

    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback": "Return a valid review JSON."}),
    );
    common::assert_ended(&status(&wf, id));

    // 2. Human rejects after ValidationExhausted on diff_review -> workflow ends rejected.
    let (h2, repo2) = Harness::new().with_git();
    let wf2 = h2.open();
    set_dial(&wf2, 100);
    h2.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    for _ in 0..3 {
        h2.agent.push_body(K::Review, json!({"bogus": true}));
    }
    let run2 = adl(&wf2, &repo2);
    let id2 = run2["workflow_id"].as_str().unwrap();
    let task2 = pending_task(&wf2, id2);
    assert_eq!(task2["reason"], "ValidationExhausted", "{task2}");
    let rejected = respond(
        &wf2,
        &task2,
        "reject",
        json!({"reason": "stopping invalid review loop"}),
    );
    assert_eq!(rejected["workflow"]["status"], "rejected", "{rejected}");
}
