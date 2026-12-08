//! A request to build something starts a run, or Tamma says plainly why it did not. It never
//! promises a start and then goes idle. Replays the v0.1.43 benchmark run `roombook-move`
//! (s1, orch-claude-opus-5-5, 2026-12-06T03:11): the Orchestrator's first start was refused,
//! its fixed start waited on the person's card, and the person's "Yes, go ahead and do it now."
//! in chat started nothing.
//!
//! "Meant to start work" is read from the turn's structure (a start that did not run, or
//! Jev reading the person's message as a request for work), never from the reply's words.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_decide::{
    point_text, Answer, DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation,
    RulesEngine,
};
use tamma_workflows::ports::{ChatReply, ToolCall};

fn reply(text: &str, calls: Vec<ToolCall>) -> ChatReply {
    ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls: calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    }
}

fn start(args: Value) -> ToolCall {
    ToolCall {
        tool: "workflow.start".into(),
        args,
    }
}

/// A start Tamma refuses. The benchmark's own first start (its checks inside
/// `context.work_state`) is now taken (see `orc_governance`), so this one also gives a top-level
/// test command that the one inside `work_state` contradicts.
fn refused_start() -> ToolCall {
    start(json!({"definition_id": "adl.issue-to-pr",
        "test_command": ["npm", "test"],
        "context": {
        "summary": "Move a booking.",
        "work_state": {"test_command": ["npm", "run", "test"], "lint_command": ["npm", "run", "lint"]}}}))
}

/// Its fixed start: unconfirmed checks at the top level, which need the person's OK.
fn proposed_start() -> ToolCall {
    start(json!({"definition_id": "adl.issue-to-pr",
        "test_command": ["npm", "run", "test"], "lint_command": ["npm", "run", "lint"],
        "context": {"summary": "Move a booking.", "work_state": "Checks: npm run test, npm run lint."}}))
}

/// A turn in project `proj`, whose folder is `repo`.
fn chat(wf: &tamma_workflows::Workflows, repo: &std::path::Path, text: &str) -> Value {
    wf.orc_project_chat(
        json!({"text": text, "project_id": "proj"}),
        "local:test",
        Some(("proj".into(), repo.to_string_lossy().into_owned())),
    )
    .unwrap()
}

#[test]
fn the_benchmark_sequence_leaves_a_card_and_tells_tamma_how_the_person_can_confirm_its_checks() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("Here's the request.", vec![refused_start()]));
    h.chat
        .push(reply("Here's the fixed request.", vec![proposed_start()]));
    h.chat.push(reply(
        "The request is waiting for your approval. You should see it in your approval list.",
        vec![],
    ));
    let first = chat(
        &wf,
        &repo,
        "# Move a booking instead of cancelling and re-booking",
    );
    let results = first["tool_results"].as_array().unwrap();
    assert_eq!(results[0]["status"], "failed", "{first}");
    assert_eq!(results[1]["status"], "approval_required", "{first}");
    // The model reads where the card is, and that the start waits only on the person's OK
    // for its check commands, which they may also give in chat (gridcalc v0.1.54, item 6).
    let next = results[1]["next"].as_str().unwrap();
    assert!(
        next.contains("Nothing has started")
            && next.contains("Approve and start")
            && next.contains("confirm in chat")
            && next.contains("written exactly as the start runs it"),
        "{next}"
    );
    let calls = h.chat.calls();
    assert!(
        calls.last().unwrap().prompt.contains(next),
        "the model never read it"
    );
    // A card waits on the person: no "not started" notice on top of it.
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());

    // "Yes, go ahead and do it now." The Orchestrator promises to report the start, and the
    // card still waits: still no notice, the card is what the person acts on.
    h.chat.push(reply(
        "A yes in chat isn't enough. I'll tell you as soon as the work has actually started.",
        vec![],
    ));
    chat(&wf, &repo, "Yes, go ahead and do it now.");
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());
    assert_eq!(h.events_of("ORC.TOOL.APPROVAL_REQUIRED").len(), 1);
}

#[test]
fn a_refused_start_with_nothing_waiting_says_the_work_did_not_start() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("Here's the request.", vec![refused_start()]));
    h.chat
        .push(reply("I'll tell you once the work has started.", vec![]));
    let out = chat(&wf, &repo, "Build the move feature");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1, "{out}");
    let m = &missed[0];
    assert_eq!(m["code"], "refused");
    assert_eq!(m["refusal"], "ORC.START.BAD_ARGUMENTS");
    assert_eq!(m["projectId"], "proj");
    assert!(m["messageId"].is_string() && m["orcId"].is_string(), "{m}");
    // Ids and closed codes only.
    let keys: std::collections::BTreeSet<_> = m.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        ["code", "messageId", "orcId", "projectId", "refusal"]
            .map(str::to_owned)
            .into_iter()
            .collect()
    );
    // The Orchestrator reads it on its next turn.
    chat(&wf, &repo, "What happened?");
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    assert!(
        prompt.contains("[chat/start.missed] No work started in that reply: the start was refused"),
        "{prompt}"
    );
}

#[test]
fn a_start_that_fails_for_another_reason_says_it_failed() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat.push(reply(
        "Starting.",
        vec![
            start(json!({"definition_id": "adl.triage"})),
            start(json!({"definition_id": "adl.triage"})),
        ],
    ));
    // The first start runs; the second in the same reply is denied, and work did start.
    let out = chat(&wf, &repo, "Triage this");
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty(), "{out}");

    // A start for another project fails without a refusal code.
    h.chat.push(reply(
        "Starting.",
        vec![start(
            json!({"definition_id": "adl.triage", "project_id": "elsewhere"}),
        )],
    ));
    let out = chat(&wf, &repo, "Triage that");
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0]["code"], "failed");
    assert!(missed[0].get("refusal").is_none(), "{}", missed[0]);
    chat(&wf, &repo, "What happened?");
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    assert!(
        prompt.contains("[chat/start.missed] No work started in that reply: the start failed"),
        "{prompt}"
    );
}

#[test]
fn a_start_over_the_action_limit_was_not_allowed_and_is_not_retried() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Four actions use up the reply's limit; the start after them does not run.
    let mut calls: Vec<ToolCall> = (0..4)
        .map(|_| ToolCall {
            tool: "nope".into(),
            args: json!({}),
        })
        .collect();
    calls.push(start(json!({"definition_id": "adl.triage"})));
    h.chat.push(reply("Done.", calls));
    let out = chat(&wf, &repo, "Triage this");
    assert_eq!(out["tool_results"][4]["status"], "denied", "{out}");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1, "{out}");
    assert_eq!(missed[0]["code"], "denied");
    assert!(missed[0].get("refusal").is_none(), "{}", missed[0]);
    // The Orchestrator reads that it was not allowed, not "fix it and start again".
    chat(&wf, &repo, "And?");
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    assert!(
        prompt.contains(
            "[chat/start.missed] No work started in that reply: the start was not allowed to run"
        ) && prompt.contains("Do not send it again on your own"),
        "{prompt}"
    );
    assert!(!prompt.contains("Fix what the refusal names"), "{prompt}");
}

/// Stands in for Jev reading every person's message as `choice` (P1) in `mode`.
#[derive(Debug)]
struct Reads {
    mode: DecisionMode,
    choice: &'static str,
}

impl DecisionEngine for Reads {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P1" {
            point.mode = self.mode;
            point.thresholds.insert("propose_work".into(), 0.8);
            point.thresholds.insert("answer".into(), 0.8);
        }
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let mut e = RulesEngine.evaluate(point, state);
        if point.id == "P1" {
            let probabilities = point_text::P1_OPTIONS
                .map(|(id, _)| {
                    let p = if id == self.choice { 0.95 } else { 0.025 };
                    (id.to_owned(), p)
                })
                .into();
            e.answers.insert(
                "intent".into(),
                Answer::Choice {
                    choice: self.choice.into(),
                    confidence: 0.95,
                    probabilities,
                },
            );
            e.engine = "jev".into();
            e.fallback_reason = None;
            if self.mode == DecisionMode::Act {
                e.chosen_action = self.choice.into();
            }
        }
        e
    }
}

/// Jev acting on a confident reading of every message as a request for work.
fn open_reading_work(h: &Harness) -> tamma_workflows::Workflows {
    open_reading(h, DecisionMode::Act, "propose_work")
}

fn open_reading(
    h: &Harness,
    mode: DecisionMode,
    choice: &'static str,
) -> tamma_workflows::Workflows {
    let mut cfg = h.config();
    cfg.ports.decisions = std::sync::Arc::new(Reads { mode, choice });
    let events = h.events.clone();
    common::open_after_tutorial(
        cfg,
        std::sync::Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap()
}

#[test]
fn a_request_for_work_answered_with_no_start_and_no_question_is_surfaced() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_reading_work(&h);
    h.chat.push(reply(
        "Got it. I'll start the work now and let you know.",
        vec![],
    ));
    chat(&wf, &repo, "Please build it");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0]["code"], "not_called");
    assert!(missed[0].get("refusal").is_none(), "{}", missed[0]);
    h.chat.push(reply("Here is where it stands.", vec![]));
    chat(&wf, &repo, "Build it now");
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    assert!(
        prompt.contains(
            "[chat/start.missed] No work started in that reply, though the person asked for work"
        ),
        "{prompt}"
    );
    assert_eq!(h.events_of("ORC.WORK.NOT_STARTED").len(), 2);

    // The same in Arabic: the signal is the turn's structure, not the reply's words.
    h.chat.push(reply("حسنًا، سأبدأ العمل الآن.", vec![]));
    chat(&wf, &repo, "ابنِ الميزة");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 3);
    assert_eq!(missed[2]["code"], "not_called");
}

#[test]
fn a_reply_that_asks_the_person_waits_on_their_answer() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_reading_work(&h);
    for text in [
        "Which room? I'll start the work as soon as you answer.",
        "أي غرفة؟ سأبدأ العمل حين تجيب.",
    ] {
        h.chat.push(reply(text, vec![]));
        chat(&wf, &repo, "Build the move feature");
    }
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());
    assert!(
        h.chat
            .calls()
            .iter()
            .all(|c| !c.prompt.contains("chat/start.missed")),
        "Tamma is never told to start it while it waits on an answer"
    );
}

#[test]
fn a_promise_is_never_read_from_the_reply_s_words() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    for text in [
        "I'll start the work now.",
        "I’m starting it.",
        "سأبدأ العمل الآن.",
    ] {
        h.chat.push(reply(text, vec![]));
        chat(&wf, &repo, "Go");
    }
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());
}

#[test]
fn a_request_with_work_started_or_waiting_is_not_flagged() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_reading_work(&h);
    // Started.
    h.chat.push(reply(
        "Started it.",
        vec![start(json!({"definition_id": "adl.triage"}))],
    ));
    chat(&wf, &repo, "Triage");
    // Proposed in this reply.
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    chat(&wf, &repo, "Build");
    // Proposed earlier and still waiting.
    h.chat
        .push(reply("It starts once you approve the card.", vec![]));
    chat(&wf, &repo, "Go");
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());
}

#[test]
fn a_waiting_start_can_be_dismissed_and_never_starts() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    let out = chat(&wf, &repo, "Build");
    let id = out["tool_results"][0]["proposal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let key = json!({"project_id": "proj", "proposal_id": id});
    let dismissed = wf.orc_dismiss_start(key.clone()).unwrap();
    assert_eq!(dismissed["state"], "dismissed");
    // Again: the same answer, and no second event.
    assert_eq!(
        wf.orc_dismiss_start(key.clone()).unwrap()["state"],
        "dismissed"
    );
    assert_eq!(
        h.events_of("ORC.START.DISMISSED"),
        vec![json!({"projectId": "proj", "proposalId": id})]
    );
    // It can no longer be approved.
    assert!(wf.orc_approve_start(key.clone(), "local:test").is_err());
    assert_eq!(wf.orc_start_proposal(key).unwrap()["state"], "dismissed");
    // Tamma reads that the person turned it down.
    chat(&wf, &repo, "Never mind.");
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    assert!(
        prompt.contains("The person dismissed the start proposal"),
        "{prompt}"
    );
    // An unknown proposal is not found.
    assert!(wf
        .orc_dismiss_start(json!({"project_id": "proj", "proposal_id": "nope"}))
        .is_err());
}

#[test]
fn a_start_that_runs_replaces_an_older_waiting_proposal() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    let out = chat(&wf, &repo, "Build");
    let id = out["tool_results"][0]["proposal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A start that needs no approval runs.
    h.chat.push(reply(
        "Started it.",
        vec![start(json!({"definition_id": "adl.triage"}))],
    ));
    let out = chat(&wf, &repo, "Triage instead");
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    // The older card can no longer start the work a second time.
    let key = json!({"project_id": "proj", "proposal_id": id});
    assert_eq!(
        wf.orc_start_proposal(key.clone()).unwrap()["state"],
        "superseded"
    );
    assert!(wf.orc_approve_start(key, "local:test").is_err());
}

#[test]
fn run_events_name_what_started_the_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let origin_of = |workflow_id: &str| -> Vec<(String, String)> {
        h.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| {
                e.event_type.starts_with("WORKFLOW.RUN.") && e.payload["workflow_id"] == workflow_id
            })
            .map(|e| {
                (
                    e.event_type.clone(),
                    e.payload["origin"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect()
    };

    // Tamma's repository check when a project is added (the benchmark's 03:12:09Z run).
    let hygiene = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-added", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = hygiene["workflow_id"].as_str().unwrap();
    let seen = origin_of(id);
    assert!(
        seen.iter().any(|(t, _)| t == "WORKFLOW.RUN.STARTED"),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|(t, _)| t == "WORKFLOW.RUN.COMPLETED"),
        "{seen:?}"
    );
    assert!(seen.iter().all(|(_, o)| o == "project_added"), "{seen:?}");

    // The person's request, started by the Orchestrator.
    h.chat.push(reply(
        "Started.",
        vec![start(json!({"definition_id": "adl.triage"}))],
    ));
    let out = chat(&wf, &repo, "Triage this");
    let id = out["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        origin_of(&id).iter().all(|(_, o)| o == "orchestrator"),
        "{:?}",
        origin_of(&id)
    );

    // A direct start.
    let direct = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "wait": false}),
            "local:test",
        )
        .unwrap();
    let id = direct["workflow_id"].as_str().unwrap();
    assert_eq!(
        origin_of(id),
        vec![("WORKFLOW.RUN.STARTED".to_owned(), "direct".to_owned())]
    );

    // A schedule.
    wf.schedule_create(
        json!({"schedule_id": "s1", "definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "*/5 * * * *"}}),
        "local:test",
    )
    .unwrap();
    h.clock.advance(30 * 60_000);
    let fired = wf.schedule_tick().unwrap();
    let id = fired["fired"][0]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let seen = origin_of(&id);
    assert!(
        !seen.is_empty() && seen.iter().all(|(_, o)| o == "schedule"),
        "{seen:?}"
    );
}

#[test]
fn a_start_that_did_not_run_is_said_even_when_the_reply_asks_something() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("Here's the request.", vec![refused_start()]));
    h.chat.push(reply("Started it! Anything else?", vec![]));
    chat(&wf, &repo, "Build the move feature");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0]["code"], "refused");
}

#[test]
fn a_start_that_fails_is_said_even_while_an_older_card_waits() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_reading_work(&h);
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    chat(&wf, &repo, "Build the move feature");
    // A new request, whose start fails: the older card does not cover it.
    h.chat.push(reply(
        "Starting the triage.",
        vec![start(
            json!({"definition_id": "adl.triage", "project_id": "elsewhere"}),
        )],
    ));
    chat(&wf, &repo, "Also triage the bug list");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0]["code"], "failed");
    // A request answered with no start while the card waits: the card is what the person
    // acts on, and Tamma is not told to send another start over it.
    h.chat
        .push(reply("Press Approve and start on the card.", vec![]));
    chat(&wf, &repo, "Go ahead");
    assert_eq!(h.events_of("ORC.WORK.NOT_STARTED").len(), 1);
}

#[test]
fn a_plain_question_is_never_read_as_a_request_for_work() {
    // Jev only recommending "a request for work" (no threshold), or acting on "a question".
    for (mode, choice) in [
        (DecisionMode::Recommend, "propose_work"),
        (DecisionMode::Act, "answer"),
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = open_reading(&h, mode, choice);
        h.chat
            .push(reply("It returns the number of pages, rounded up.", vec![]));
        chat(&wf, &repo, "What does pageCount return");
        assert!(
            h.events_of("ORC.WORK.NOT_STARTED").is_empty(),
            "{mode:?} {choice}"
        );
    }
}

#[test]
fn a_start_proposal_that_no_longer_waits_cannot_be_dismissed() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let propose = |text: &str| -> String {
        h.chat
            .push(reply("It waits for your approval.", vec![proposed_start()]));
        chat(&wf, &repo, text)["tool_results"][0]["proposal_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let key = |id: &str| json!({"project_id": "proj", "proposal_id": id});
    let message = |e: tamma_workflows::WorkflowError| e.message;

    // Replaced by a newer proposal.
    let older = propose("Build");
    let newer = propose("Build it this way");
    let e = message(wf.orc_dismiss_start(key(&older)).unwrap_err());
    assert!(e.contains("no longer waiting (state: superseded)"), "{e}");
    // Being approved right now.
    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite"))
        .unwrap()
        .execute(
            "UPDATE orc_messages SET state = 'approving' WHERE message_id = ?1",
            [&newer],
        )
        .unwrap();
    let e = message(wf.orc_dismiss_start(key(&newer)).unwrap_err());
    assert!(e.contains("already being approved"), "{e}");
    assert!(h.events_of("ORC.START.DISMISSED").is_empty());
}

#[test]
fn an_approved_start_cannot_be_dismissed() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    let out = chat(&wf, &repo, "Build");
    let key = json!({"project_id": "proj", "proposal_id": out["tool_results"][0]["proposal_id"]});
    wf.orc_approve_start(key.clone(), "local:test").unwrap();
    let e = wf.orc_dismiss_start(key).unwrap_err().message;
    assert!(e.contains("no longer waiting (state: approved)"), "{e}");
}

#[test]
fn a_start_that_fails_without_a_card_leaves_the_waiting_card_in_place() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    let out = chat(&wf, &repo, "Build");
    let key = json!({"project_id": "proj", "proposal_id": out["tool_results"][0]["proposal_id"]});
    h.chat.push(reply(
        "Starting it.",
        vec![start(json!({"definition_id": "adl.no-such-flow"}))],
    ));
    let out = chat(&wf, &repo, "Try another flow");
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(
        wf.orc_start_proposal(key.clone()).unwrap()["state"],
        "recorded"
    );
    wf.orc_approve_start(key, "local:test").unwrap();
}

#[test]
fn a_dry_run_leaves_the_waiting_card_alone_and_is_not_work_started() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    let out = chat(&wf, &repo, "Build");
    let key = json!({"project_id": "proj", "proposal_id": out["tool_results"][0]["proposal_id"]});
    h.chat.push(reply(
        "Here is the plan, nothing landed.",
        vec![start(
            json!({"definition_id": "adl.triage", "dry_run": true}),
        )],
    ));
    let out = chat(&wf, &repo, "Show me the plan first");
    let result = &out["tool_results"][0];
    assert_eq!(result["status"], "completed", "{out}");
    assert_eq!(result["dry_run"], true, "{out}");
    // The card still waits, and can still start the work.
    assert_eq!(
        wf.orc_start_proposal(key.clone()).unwrap()["state"],
        "recorded"
    );
    // The event says it was a dry run, so the app leaves the card alone too.
    let completed = h.events_of("ORC.TOOL.COMPLETED");
    assert_eq!(completed.last().unwrap()["dryRun"], true, "{completed:?}");
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());
    wf.orc_approve_start(key, "local:test").unwrap();
    // A real start's event carries no dry-run flag.
    let approved = h.events_of("ORC.TOOL.COMPLETED");
    assert!(approved.last().unwrap().get("dryRun").is_none());
}

/// A dry run's `needs_person`, for `args` in a fresh project whose confirmed commands are
/// `config` (none when it is `None`), at autonomy `setting` (the default when `None`).
fn dry_run_needs(args: Value, config: Option<Value>, setting: Option<u8>) -> Value {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    if let Some(config) = config {
        wf.set_project_config(std::sync::Arc::new(move |_| Ok(config.clone())));
    }
    if let Some(value) = setting {
        wf.governance_dial_set(json!({"value": value}), "local:test")
            .unwrap();
    }
    let mut args = args;
    args["dry_run"] = json!(true);
    h.chat
        .push(reply("Here is what it would take.", vec![start(args)]));
    let out = chat(&wf, &repo, "What would it take?");
    let result = &out["tool_results"][0];
    assert_eq!(result["status"], "completed", "{out}");
    assert!(result.get("proposal_id").is_none(), "{out}");
    assert!(h.events_of("ORC.TOOL.APPROVAL_REQUIRED").is_empty());
    result["result"]["needs_person"].clone()
}

#[test]
fn a_dry_run_names_only_what_a_real_start_would_need() {
    // The setting asks, and the start has no checks.
    assert_eq!(
        dry_run_needs(json!({"definition_id": "adl.triage"}), None, Some(0)),
        json!(["approval_setting"])
    );
    let checks = json!({"definition_id": "adl.issue-to-pr",
        "test_command": ["npm", "run", "test"], "lint_command": ["npm", "run", "lint"]});
    let test_confirmed = json!({
        "test_command_confirmed": ["npm", "run", "test"],
        "test_command_fingerprint": "a".repeat(64),
        "test_command_current_fingerprint": "a".repeat(64),
        "confirmed_commands": [["npm", "run", "test"]],
    });
    // One check confirmed, the other not: only the other is named. (At full autonomy, so
    // running a confirmed command needs no one; below it, every check waits on the person.)
    assert_eq!(
        dry_run_needs(checks.clone(), Some(test_confirmed), Some(100)),
        json!(["unconfirmed_lint_command"])
    );
    assert_eq!(
        dry_run_needs(
            checks,
            Some(json!({"confirmed_commands": [["npm", "run", "lint"]]})),
            Some(100)
        ),
        json!(["unconfirmed_test_command"])
    );
}

#[test]
fn a_real_start_may_follow_a_dry_run_in_the_same_reply() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat.push(reply(
        "Planned it, then started it.",
        vec![
            start(json!({"definition_id": "adl.triage", "dry_run": true})),
            start(json!({"definition_id": "adl.triage"})),
        ],
    ));
    let out = chat(&wf, &repo, "Plan it, then triage it");
    let results = &out["tool_results"];
    assert_eq!(results[0]["dry_run"], true, "{out}");
    // The dry run started nothing, so the real start is not "already started".
    assert_eq!(results[1]["status"], "completed", "{out}");
    assert!(results[1].get("dry_run").is_none(), "{out}");
    assert!(results[1]["result"]["workflow_id"].is_string(), "{out}");
}

#[test]
fn a_dry_run_that_would_need_the_person_makes_no_card_and_replaces_none() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat
        .push(reply("It waits for your approval.", vec![proposed_start()]));
    let out = chat(&wf, &repo, "Build");
    let key = json!({"project_id": "proj", "proposal_id": out["tool_results"][0]["proposal_id"]});
    // The same start as a dry run: its checks are unconfirmed, then also the setting asks.
    let mut dry = proposed_start();
    dry.args["dry_run"] = json!(true);
    for (setting, needs) in [
        (
            None,
            json!(["unconfirmed_test_command", "unconfirmed_lint_command"]),
        ),
        (
            Some(0),
            json!([
                "approval_setting",
                "unconfirmed_test_command",
                "unconfirmed_lint_command"
            ]),
        ),
    ] {
        if let Some(value) = setting {
            wf.governance_dial_set(json!({"value": value}), "local:test")
                .unwrap();
        }
        h.chat
            .push(reply("Here is what it would take.", vec![dry.clone()]));
        let out = chat(&wf, &repo, "What would it take?");
        let result = &out["tool_results"][0];
        assert_eq!(result["status"], "completed", "{out}");
        assert_eq!(result["dry_run"], true, "{out}");
        assert_eq!(result["result"]["started"], false, "{out}");
        assert_eq!(result["result"]["needs_person"], needs, "{out}");
        // No card: no proposal id, and Tamma is not told that approving starts anything.
        assert!(result.get("proposal_id").is_none(), "{out}");
        let said = result.to_string();
        assert!(said.contains("no card was made"), "{said}");
        assert!(
            !said.contains("Approve and start") && !said.contains("work starts"),
            "{said}"
        );
        // The older card still waits, and no new one was recorded.
        assert_eq!(
            wf.orc_start_proposal(key.clone()).unwrap()["state"],
            "recorded"
        );
        assert_eq!(h.events_of("ORC.TOOL.APPROVAL_REQUIRED").len(), 1);
        let completed = h.events_of("ORC.TOOL.COMPLETED");
        assert_eq!(completed.last().unwrap()["dryRun"], true, "{completed:?}");
        assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());
    }
}
