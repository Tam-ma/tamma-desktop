//! A request to build something starts a run, or Tamma says plainly why it did not. It never
//! promises a start and then goes idle. Replays the v0.1.43 benchmark run `roombook-move`
//! (s1, orch-claude-opus-5-5, 2026-12-06T03:11): the Orchestrator's first start was refused,
//! its fixed start waited on the person's card, and the person's "Yes, go ahead and do it now."
//! in chat started nothing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::ports::{ChatReply, ToolCall};

fn reply(text: &str, calls: Vec<ToolCall>) -> ChatReply {
    ChatReply {
        model: None,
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

/// The Orchestrator's start in the benchmark, with its checks inside `context.work_state`.
fn refused_start() -> ToolCall {
    start(json!({"definition_id": "adl.issue-to-pr", "context": {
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
fn the_benchmark_sequence_leaves_a_card_and_tells_tamma_a_chat_reply_cannot_approve_it() {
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
    // The model reads where the card is, and that a chat reply cannot approve it.
    let next = results[1]["next"].as_str().unwrap();
    assert!(
        next.contains("Nothing has started")
            && next.contains("Approve and start")
            && next.contains("A reply in chat cannot approve it"),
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
fn a_denied_start_names_its_status() {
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

    // A start for another project only fails (no closed code): its status names it.
    h.chat.push(reply(
        "Starting.",
        vec![start(
            json!({"definition_id": "adl.triage", "project_id": "elsewhere"}),
        )],
    ));
    chat(&wf, &repo, "Triage that");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0]["code"], "refused");
    assert_eq!(missed[0]["refusal"], "failed");
}

#[test]
fn a_reply_that_promises_a_start_without_sending_one_is_surfaced() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    h.chat.push(reply(
        "Got it. I'll start the work now and let you know.",
        vec![],
    ));
    chat(&wf, &repo, "Please build it");
    let missed = h.events_of("ORC.WORK.NOT_STARTED");
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0]["code"], "not_called");
    assert!(missed[0].get("refusal").is_none(), "{}", missed[0]);
    chat(&wf, &repo, "And?");
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    assert!(
        prompt.contains("[chat/start.missed] No work started in that reply, though it said the work would start"),
        "{prompt}"
    );

    // Saying nothing started, or answering a question, is not a promise.
    for text in [
        "Nothing has started yet. Which room should it use?",
        "The run started yesterday and is waiting on you.",
        "I'm starting to think the test is flaky.",
        "I'll start with a question: which room?",
    ] {
        h.chat.push(reply(text, vec![]));
        chat(&wf, &repo, "Status?");
    }
    assert_eq!(h.events_of("ORC.WORK.NOT_STARTED").len(), 1);
}

#[test]
fn every_promise_phrase_is_caught() {
    for text in [
        "I will begin right away.",
        "Let me kick off the work.",
        "I'm going to launch it.",
        "I am now starting the run.",
        "I'll tell you when work starts.",
        "I'll start on it.",
        "I’ll start the work now.",
        "I’m starting it.",
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        h.chat.push(reply(text, vec![]));
        chat(&wf, &repo, "Go");
        assert_eq!(h.events_of("ORC.WORK.NOT_STARTED").len(), 1, "{text}");
    }
}

#[test]
fn a_promise_with_work_started_or_waiting_is_not_flagged() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Started.
    h.chat.push(reply(
        "I'll start it now.",
        vec![start(json!({"definition_id": "adl.triage"}))],
    ));
    chat(&wf, &repo, "Triage");
    // Proposed in this reply.
    h.chat.push(reply(
        "I'll start once you approve.",
        vec![proposed_start()],
    ));
    chat(&wf, &repo, "Build");
    // Proposed earlier and still waiting.
    h.chat
        .push(reply("I'll start once you approve the card.", vec![]));
    chat(&wf, &repo, "Go");
    assert!(h.events_of("ORC.WORK.NOT_STARTED").is_empty());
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
