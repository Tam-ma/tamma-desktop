//! #255: a run the Orchestrator is responsible for fails, nothing is pending, and the
//! Orchestrator's last reply said the run was going. Before the fix nothing woke it, so the
//! project sat silent until the person wrote "Continue". Now the failure records a wake-up
//! that tells it to start the run again or ask the person a real question.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::Workflows;

type Woken = Arc<Mutex<Vec<(String, String)>>>;

fn recording_waker(wf: &Workflows) -> Woken {
    let woken: Woken = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    woken
}

/// A run pointed at a missing base ref, which fails cleanly at the implement step.
/// `extra` adds what the caller started it with.
fn failing_run(wf: &Workflows, repo: &Path, principal: &str, extra: Value) -> Value {
    let mut args = json!({
        "definition_id": "adl.issue-to-pr",
        "project_id": "proj",
        "repo_path": repo,
        "base_ref": "refs/heads/does-not-exist",
    });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    let status = wf.workflow_start(args, principal).unwrap();
    assert_eq!(status["status"], "failed", "{status}");
    status
}

fn triggers(h: &Harness) -> Vec<(String, String, Value)> {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT message_id, kind, body FROM orc_messages
             WHERE project_id = 'proj' AND channel = 'trigger' ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([], |r| {
        let body: String = r.get(2)?;
        Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&body).unwrap()))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[test]
fn a_failed_orchestrator_run_wakes_the_orchestrator_to_retry_or_ask() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let woken = recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    // A run a person started directly shows its failure to that person: nothing wakes.
    failing_run(&wf, &repo, "local:test", json!({}));
    assert!(woken.lock().unwrap().is_empty());
    assert!(triggers(&h).is_empty());

    // The benchmark: the Orchestrator started the run itself.
    let orc = "orc:proj:orc-test";
    let run = failing_run(&wf, &repo, orc, json!({}));
    let rows = triggers(&h);
    assert_eq!(rows.len(), 1);
    let (message_id, kind, body) = &rows[0];
    assert_eq!(kind, "run.failed");
    assert_eq!(body["workflow_id"], run["workflow_id"]);
    assert_eq!(body["stage_id"], "research");
    assert_eq!(body["must_ask"], false);
    let text = body["text"].as_str().unwrap();
    assert!(
        text.contains("stopped before it finished, at its research step"),
        "{text}"
    );
    assert!(
        text.contains("resume or start it again so work continues until it is done"),
        "{text}"
    );
    assert_eq!(
        *woken.lock().unwrap(),
        vec![("proj".to_owned(), message_id.clone())]
    );
    let received = h.events_of("ORC.TRIGGER.RECEIVED");
    assert_eq!(received.len(), 1);
    assert_eq!(received[0]["kind"], "run.failed");
    assert_eq!(received[0]["workflowId"], run["workflow_id"]);

    // The wake runs a real Orchestrator turn that reads why the run stopped.
    let out = wf.orc_wake("proj", message_id).unwrap();
    assert!(out.is_object(), "{out}");
    let turn = h.chat.calls().last().cloned().unwrap();
    assert!(turn.prompt.contains(text), "{}", turn.prompt);
    assert_eq!(
        wf.orc_wake("proj", message_id).unwrap()["state"],
        "already_handled"
    );

    // A run started from the Orchestrator's proposal (the person approved it) is its too.
    failing_run(
        &wf,
        &repo,
        "local:test",
        json!({"input": {"original_request": "Fix the duration parser"}}),
    );
    assert_eq!(woken.lock().unwrap().len(), 2);

    // Work continues until done: a third, fourth, and fifth failure still wake the
    // Orchestrator with `must_ask: false` so it can keep fixing and retrying.
    failing_run(&wf, &repo, orc, json!({}));
    let rows = triggers(&h);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].2["must_ask"], false);
    let last = rows[2].2["text"].as_str().unwrap();
    assert!(last.contains("resume or start it again"), "{last}");
    assert_eq!(woken.lock().unwrap().len(), 3);

    failing_run(&wf, &repo, orc, json!({}));
    failing_run(&wf, &repo, orc, json!({}));
    assert_eq!(triggers(&h).len(), 5);
    assert_eq!(woken.lock().unwrap().len(), 5);

    // A message from the person resets the consecutive-failure counter.
    wf.orc_chat(
        json!({"text": "Try once more", "project_id": "proj"}),
        "local:test",
    )
    .unwrap();
    failing_run(&wf, &repo, orc, json!({}));
    let rows = triggers(&h);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[5].2["retries"], 0);
    assert_eq!(rows[5].2["must_ask"], false);
    let after = rows[5].2["text"].as_str().unwrap();
    assert!(after.contains("resume or start it again"), "{after}");
    assert_eq!(woken.lock().unwrap().len(), 6);
}

/// The failure message can quote agent and tool output: the wake shows it fenced as data.
#[test]
fn the_failure_message_reaches_the_orchestrator_as_untrusted_data() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    failing_run(&wf, &repo, "orc:proj:orc-test", json!({}));
    let text = triggers(&h)[0].2["text"].as_str().unwrap().to_owned();
    let open = text.find("<untrusted_issue_data>").expect("fenced");
    let close = text.find("</untrusted_issue_data>").expect("closed");
    let inside = &text[open..close];
    assert!(
        !inside.trim().is_empty(),
        "failure reason is inside the untrusted fence: {text}"
    );
    assert!(
        text[close..].contains("resume or start it again"),
        "the instructions sit outside the fence: {text}"
    );
}

fn project_folder(wf: &Workflows, repo: &Path) {
    let folder = repo.to_path_buf();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
}

fn start_call(test_command: bool) -> ChatReply {
    let mut args = json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1"});
    if test_command {
        args["test_command"] = json!(["true"]);
    }
    ChatReply {
        models: Default::default(),
        text: "Starting it again with the cause fixed.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args,
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    }
}

fn runs(h: &Harness) -> Vec<(String, String, Value)> {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut stmt = conn
        .prepare("SELECT workflow_id, status, params FROM workflows ORDER BY created_at, rowid")
        .unwrap();
    stmt.query_map([], |r| {
        let params: String = r.get(2)?;
        Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&params).unwrap()))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// Repeated failures do not lock out the Orchestrator: even after three consecutive failures
/// it still wakes in its own checkout and may start another run to finish the work.
#[test]
fn repeated_failure_wakes_still_allow_starting_another_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    project_folder(&wf, &repo);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let orc = "orc:proj:orc-test";
    for _ in 0..3 {
        failing_run(&wf, &repo, orc, json!({}));
    }
    assert_eq!(runs(&h).len(), 3);
    let rows = triggers(&h);
    assert_eq!(rows[2].2["must_ask"], false);
    // An earlier wake may start a run, in its own orch worktree.
    h.chat.push(start_call(false));
    let out = wf.orc_wake("proj", &rows[1].0).unwrap();
    common::assert_ended(&out["tool_results"][0]);
    assert_eq!(runs(&h).len(), 4);
    // The turn runs in its own checkout and is told so: a cd into the person's folder from
    // the prompt would ask for approval at every read.
    let turn = h.chat.calls().last().cloned().unwrap();
    let cwd = turn
        .cwd
        .clone()
        .expect("the turn runs in the project's orch worktree");
    assert_ne!(cwd, repo);
    assert!(
        turn.prompt.contains("your own checkout of this project"),
        "{}",
        turn.prompt
    );
    // The third wake is NOT locked out: it may propose or start another run.
    h.chat.push(start_call(true));
    let out = wf.orc_wake("proj", &rows[2].0).unwrap();
    assert_ne!(out["tool_results"][0]["status"], "denied", "{out}");
}

/// The count is of failures in a row: a run that finishes starts it again.
#[test]
fn a_finished_run_starts_the_failure_count_again() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let orc = "orc:proj:orc-test";
    failing_run(&wf, &repo, orc, json!({}));
    failing_run(&wf, &repo, orc, json!({}));
    let done = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "project_id": "proj",
                   "repo_path": repo, "test_command": ["true"]}),
            orc,
        )
        .unwrap();
    common::assert_ended(&done);
    failing_run(&wf, &repo, orc, json!({}));
    // The finished run may wake the Orchestrator too (not done, or fixing): only failures count.
    let rows: Vec<_> = triggers(&h)
        .into_iter()
        .filter(|r| r.1 == "run.failed")
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].2["retries"], 0);
    assert_eq!(rows[2].2["must_ask"], false);
}

/// A run started again from a run.failed wake serves the person's request, not the wake-up
/// text, so its completion check compares the work with what the person asked for.
#[test]
fn a_restarted_run_keeps_the_persons_request() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    project_folder(&wf, &repo);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let request = "Fix the duration parser so 1h30m reads as ninety minutes";
    failing_run(
        &wf,
        &repo,
        "orc:proj:orc-test",
        json!({"input": {"original_request": request}}),
    );
    let wake = triggers(&h)[0].0.clone();

    // Started again with a new test command, it needs the person: the proposal carries the
    // person's request.
    h.chat.push(start_call(true));
    let out = wf.orc_wake("proj", &wake).unwrap();
    let result = &out["tool_results"][0];
    assert_eq!(result["status"], "approval_required", "{out}");
    assert!(
        result.get("proposal").is_none(),
        "orc_wake must not return proposal bodies: {result}"
    );
    let stored_body: Value = serde_json::from_str(
        &rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite"))
            .unwrap()
            .query_row(
                "SELECT body FROM orc_messages WHERE message_id = ?1",
                [result["proposal_id"].as_str().unwrap()],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stored_body["input"]["original_request"], request);

    // Started again directly (a flow that needs nothing new), the run itself carries it, and
    // its completion check reads it as the request to compare the result with.
    let wake = {
        failing_run(
            &wf,
            &repo,
            "orc:proj:orc-test",
            json!({"input": {"original_request": request}}),
        );
        triggers(&h).last().unwrap().0.clone()
    };
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Triaging it first.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-1"}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let out = wf.orc_wake("proj", &wake).unwrap();
    common::assert_ended(&out["tool_results"][0]);
    let (id, _, params) = runs(&h).last().cloned().unwrap();
    assert_eq!(params["input"]["original_request"], request);
    wf.drive(&id).unwrap();
    let checks: Vec<String> = h
        .chat
        .calls()
        .into_iter()
        .filter(|c| c.text == "Completion check" && c.run_id.as_deref() == Some(id.as_str()))
        .map(|c| c.prompt)
        .collect();
    assert!(!checks.is_empty(), "the restarted run was checked");
    for prompt in checks {
        assert!(prompt.contains(request), "{prompt}");
        assert!(!prompt.contains("stopped before it finished"), "{prompt}");
    }
}

/// A run started again after a failure keeps the failed run's asked items: what the person
/// added on a card, and what they dropped (which stays dropped).
#[test]
fn rev_a_run_started_again_has_no_asked_items() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    project_folder(&wf, &repo);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let request = "Fix the duration parser so 1h30m reads as ninety minutes";
    let failed = failing_run(
        &wf,
        &repo,
        "orc:proj:orc-test",
        json!({"input": {"original_request": request}}),
    );
    let failed = failed["workflow_id"].as_str().unwrap().to_owned();
    let ledger = json!({"items": [
        {"id": "ASK-1", "source": "m1", "kind": "message", "quote": request},
        {"id": "ASK-2", "source": "task-9", "kind": "reply", "quote": "Also accept 90m."},
        {"id": "ASK-3", "source": "m1", "kind": "message", "quote": "Rewrite the parser in Go.",
         "decision": {"outcome": "dropped", "by": "local:test", "card": "bm-1", "at": "2026-01-01T00:00:00Z"}},
    ]});
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO receipts (scope, command_id, digest, response, created_at)
         VALUES ('inputs.kept.requirements.asked', ?1, 'kept', ?2, '2026-01-01T00:00:00Z')",
        rusqlite::params![failed, ledger.to_string()],
    )
    .unwrap();
    let wake = triggers(&h).last().unwrap().0.clone();
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Triaging it first.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-1"}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let out = wf.orc_wake("proj", &wake).unwrap();
    common::assert_ended(&out["tool_results"][0]);
    let (id, _, _) = runs(&h).last().cloned().unwrap();
    assert_ne!(id, failed);
    let kept: String = db
        .query_row(
            "SELECT response FROM receipts WHERE scope = 'inputs.kept.requirements.asked' AND command_id = ?1",
            [&id],
            |r| r.get(0),
        )
        .expect("the run started again has the asked items");
    let kept: Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept["items"], ledger["items"], "{kept}");
    wf.drive(&id).unwrap();
    let checks: Vec<String> = h
        .chat
        .calls()
        .into_iter()
        .filter(|c| c.text == "Completion check" && c.run_id.as_deref() == Some(id.as_str()))
        .map(|c| c.prompt)
        .collect();
    assert!(!checks.is_empty(), "the restarted run was checked");
    for prompt in checks {
        assert!(prompt.contains("Asked item ASK-2"), "{prompt}");
        assert!(!prompt.contains("Rewrite the parser in Go."), "{prompt}");
    }
}

/// A start that is not a restart cannot take another run's asked items.
#[test]
fn a_start_cannot_name_another_runs_asked_items() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    project_folder(&wf, &repo);
    let failed = failing_run(
        &wf,
        &repo,
        "local:test",
        json!({"input": {"original_request": "A"}}),
    );
    let failed = failed["workflow_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO receipts (scope, command_id, digest, response, created_at)
         VALUES ('inputs.kept.requirements.asked', ?1, 'kept', ?2, '2026-01-01T00:00:00Z')",
        rusqlite::params![
            failed,
            json!({"items": [{"id": "ASK-1", "source": "m1", "kind": "message", "quote": "A"}]})
                .to_string()
        ],
    )
    .unwrap();
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Starting.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-2", "input": {"asked_from": failed}}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    wf.orc_chat(
        json!({"text": "Triage it.", "project_id": "proj"}),
        "local:test",
    )
    .unwrap();
    let (id, _, params) = runs(&h).last().cloned().unwrap();
    assert_ne!(id, failed);
    assert!(params["input"].get("asked_from").is_none(), "{params}");
    let kept: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM receipts WHERE scope = 'inputs.kept.requirements.asked' AND command_id = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 0);
}

/// A run started with another project's run as `asked_from` does not take its asked items.
#[test]
fn a_run_does_not_take_another_projects_asked_items() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let other = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "project_id": "other", "issue_id": "O-1", "dry_run": true}),
            "local:test",
        )
        .unwrap();
    let other = other["workflow_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO receipts (scope, command_id, digest, response, created_at)
         VALUES ('inputs.kept.requirements.asked', ?1, 'kept', ?2, '2026-01-01T00:00:00Z')",
        rusqlite::params![
            other,
            json!({"items": [{"id": "ASK-1", "source": "m1", "kind": "message", "quote": "A"}]})
                .to_string()
        ],
    )
    .unwrap();
    let mine = failing_run(
        &wf,
        &repo,
        "local:test",
        json!({"input": {"original_request": "B", "asked_from": other}}),
    );
    let kept: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM receipts WHERE scope = 'inputs.kept.requirements.asked' AND command_id = ?1",
            [mine["workflow_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 0);
}
