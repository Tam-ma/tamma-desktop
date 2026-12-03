//! #255: a run the Orchestrator is responsible for fails, nothing is pending, and the
//! Orchestrator's last reply said the run was going. Before the fix nothing woke it, so the
//! project sat silent until the person wrote "Continue". Now the failure records a wake-up
//! that tells it to start the run again or ask the person a real question.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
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

/// The shape of the benchmark's first run: a fix run with no test command, which stops at
/// the implement step. `extra` adds what the caller started it with.
fn failing_run(wf: &Workflows, repo: &Path, principal: &str, extra: Value) -> Value {
    let mut args =
        json!({"definition_id": "adl.issue-to-pr", "project_id": "proj", "repo_path": repo});
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    let status = wf.workflow_start(args, principal).unwrap();
    assert_eq!(status["status"], "failed", "{status}");
    assert_eq!(
        status["escalation"]["code"],
        "IMPLEMENT.TEST_COMMAND.MISSING"
    );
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
    assert_eq!(body["stage_id"], "implement");
    let text = body["text"].as_str().unwrap();
    assert!(
        text.contains("Set a test command for this project."),
        "{text}"
    );
    assert!(
        text.contains("start it again, or ask the person one specific question"),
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

    // Retries are bounded: the third failure in a row since the person last wrote says ask.
    failing_run(&wf, &repo, orc, json!({}));
    let rows = triggers(&h);
    assert_eq!(rows.len(), 3);
    let last = rows[2].2["text"].as_str().unwrap();
    assert!(last.contains("Don't start another run"), "{last}");
    assert!(last.contains("ask them one specific question"), "{last}");

    // A message from the person starts the count again.
    wf.orc_chat(
        json!({"text": "Try once more", "project_id": "proj"}),
        "local:test",
    )
    .unwrap();
    failing_run(&wf, &repo, orc, json!({}));
    let rows = triggers(&h);
    let after = rows[3].2["text"].as_str().unwrap();
    assert!(after.contains("start it again"), "{after}");
    assert_eq!(woken.lock().unwrap().len(), 4);
}
