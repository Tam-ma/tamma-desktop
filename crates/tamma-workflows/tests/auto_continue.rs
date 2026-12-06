//! Work until done (v0.1.43 benchmark, tabby-currency): a run's plan review failed because the
//! reviewer's model was unavailable. The run failed, the Orchestrator's wake-up turn spent its
//! actions on lookups and a refused account switch, said "I reached the limit for actions in
//! this reply", and nothing resumed the run until the person pressed "Continue".
//!
//! A run that stops for a reason Tamma recovers from (a provider or model error) is now
//! continued by Tamma itself, a bounded number of times per step. At the bound, or when no
//! account can run the step, the run stops and the person is told why.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey;
use tamma_workflows::orc::{AUTO_CONTINUE_LIMIT, AUTO_CONTINUE_PRINCIPAL};
use tamma_workflows::ports::{ChatReply, PortError, Scripted, ToolCall};
use tamma_workflows::Workflows;

const ORC: &str = "orc:proj:orc-test";

type Woken = Arc<Mutex<Vec<(String, String)>>>;

fn recording_waker(wf: &Workflows) -> Woken {
    let woken: Woken = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    woken
}

/// The benchmark's failure: the reviewer's provider answered "Model is unavailable".
fn model_unavailable() -> Scripted {
    Scripted::Fail(PortError {
        reason: Some("unknown".into()),
        ..PortError::fatal("Upstream request failed: Model is unavailable.")
    })
}

fn start(wf: &Workflows, repo: &std::path::Path) -> Value {
    wf.workflow_start(
        json!({"definition_id": "adl.issue-to-pr", "project_id": "proj",
               "repo_path": repo, "test_command": ["true"]}),
        ORC,
    )
    .unwrap()
}

/// `(kind, body)` of the project's messages on `channel`, in order.
fn messages(h: &Harness, channel: &str) -> Vec<(String, Value)> {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT kind, body FROM orc_messages
             WHERE project_id = 'proj' AND channel = ?1 ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([channel], |r| {
        let body: String = r.get(1)?;
        Ok((r.get(0)?, serde_json::from_str(&body).unwrap()))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn notes(h: &Harness, kind: &str) -> Vec<String> {
    messages(h, "chat")
        .into_iter()
        .filter(|(k, _)| k == kind)
        .map(|(_, b)| b["text"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_run_that_fails_once_for_a_model_error_continues_by_itself_to_the_end() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push(DocumentTypeKey::Review, model_unavailable());

    let run = start(&wf, &repo);

    // No person action: the run reached its end.
    common::assert_ended(&run);
    assert_eq!(h.events_of("WORKFLOW.RUN.FAILED").len(), 1);
    let resumed = h.events_of("WORKFLOW.RUN.RESUMED");
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0]["resumed_by"], AUTO_CONTINUE_PRINCIPAL);
    // The Orchestrator is not asked to pick it up: Tamma already did.
    assert!(
        messages(&h, "trigger")
            .iter()
            .all(|(kind, _)| kind != "run.failed"),
        "{:?}",
        messages(&h, "trigger")
    );
    // The thread says what happened and that Tamma is continuing.
    let said = notes(&h, "run.auto_continued");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("Model is unavailable"), "{}", said[0]);
    assert!(
        said[0].contains(&format!("try 1 of {AUTO_CONTINUE_LIMIT}")),
        "{}",
        said[0]
    );
}

#[test]
fn a_step_that_keeps_failing_stops_at_the_cap_and_says_why() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let woken = recording_waker(&wf);
    project_folder(&wf, &repo);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    for _ in 0..=AUTO_CONTINUE_LIMIT {
        h.agent.push(DocumentTypeKey::Review, model_unavailable());
    }

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    let limit = usize::try_from(AUTO_CONTINUE_LIMIT).unwrap();
    assert_eq!(h.events_of("WORKFLOW.RUN.RESUMED").len(), limit);
    assert_eq!(h.events_of("WORKFLOW.RUN.FAILED").len(), limit + 1);
    assert_eq!(notes(&h, "run.auto_continued").len(), limit);
    // The person is told, in the thread, why Tamma stopped.
    let stopped = notes(&h, "run.stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert!(
        stopped[0].contains(&format!("{} times in a row", limit + 1)),
        "{}",
        stopped[0]
    );
    assert!(
        stopped[0].contains("Model is unavailable"),
        "{}",
        stopped[0]
    );
    assert!(stopped[0].contains("stopped trying"), "{}", stopped[0]);
    // The Orchestrator is woken to tell the person, and may not resume the run itself.
    let triggers = messages(&h, "trigger");
    let (kind, body) = triggers.last().unwrap();
    assert_eq!(kind, "run.failed");
    assert_eq!(body["workflow_id"], run["workflow_id"]);
    assert_eq!(body["must_ask"], true, "{body}");
    assert_eq!(woken.lock().unwrap().len(), 1);
    let wake = woken.lock().unwrap()[0].1.clone();
    h.chat.push(ChatReply {
        model: None,
        text: "Resuming it.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.resume".into(),
            args: json!({"workflow_id": run["workflow_id"]}),
        }],
        provider_instance_id: None,
        output_tokens: 1,
    });
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "denied", "{out}");
    assert_eq!(h.events_of("WORKFLOW.RUN.RESUMED").len(), limit);
}

#[test]
fn no_account_for_the_step_stops_at_once_and_says_why() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push(
        DocumentTypeKey::Review,
        Scripted::Fail(PortError {
            reason: Some("provider_turn.no_ready_provider".into()),
            ..PortError::fatal("No AI provider is ready yet.")
        }),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    assert!(h.events_of("WORKFLOW.RUN.RESUMED").is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
    let stopped = notes(&h, "run.stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert!(stopped[0].contains("No account can run"), "{}", stopped[0]);
    let triggers = messages(&h, "trigger");
    assert_eq!(triggers.last().unwrap().1["must_ask"], true);
}

fn project_folder(wf: &Workflows, repo: &std::path::Path) {
    let folder = repo.to_path_buf();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
}

fn reply(text: &str, calls: &[(&str, Value)]) -> ChatReply {
    ChatReply {
        model: None,
        text: text.into(),
        tool_calls: calls
            .iter()
            .map(|(tool, args)| ToolCall {
                tool: (*tool).into(),
                args: args.clone(),
            })
            .collect(),
        provider_instance_id: None,
        output_tokens: 1,
    }
}

/// The benchmark's reply: lookups first, then the action that matters. Lookups do not use up
/// the reply's actions, so the resume runs instead of being dropped.
#[test]
fn lookups_do_not_use_up_the_actions_of_a_reply() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    // A run a person started fails for a reason Tamma does not continue by itself.
    let failed = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "project_id": "proj",
                   "repo_path": repo, "base_ref": "refs/heads/does-not-exist"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(failed["status"], "failed", "{failed}");
    let id = failed["workflow_id"].clone();
    h.chat.push(reply(
        "Checking where it stands.",
        &[
            ("workflow.status", json!({"workflow_id": id})),
            ("workflow.list", json!({})),
            ("provider.accounts", json!({})),
            ("governance.dial.get", json!({})),
        ],
    ));
    h.chat.push(reply(
        "Resuming it.",
        &[("workflow.resume", json!({"workflow_id": id, "wait": false}))],
    ));
    h.chat.push(reply("It is running again.", &[]));

    let out = wf
        .orc_chat(
            json!({"text": "Why did it stop?", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();

    let tools: Vec<&str> = out["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tool"].as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        [
            "workflow.status",
            "workflow.list",
            "provider.accounts",
            "governance.dial.get",
            "workflow.resume"
        ],
        "{out}"
    );
    assert_eq!(out["reply"], "It is running again.", "{out}");
}

/// Calls past a reply's action limit are told to the model, never dropped in silence.
#[test]
fn actions_past_the_limit_are_refused_out_loud() {
    let (h, _repo) = Harness::new().with_git();
    let wf = h.open();
    let cancels: Vec<(&str, Value)> = (0..=tamma_workflows::orc::MAX_TOOL_CALLS)
        .map(|_| ("workflow.cancel", json!({"workflow_id": "wf-missing"})))
        .collect();
    h.chat.push(reply("Cancelling.", &cancels));
    h.chat.push(reply("Done.", &[]));

    let out = wf
        .orc_chat(
            json!({"text": "Cancel them", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();

    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(results.len(), cancels.len(), "{out}");
    let last = results.last().unwrap();
    assert_eq!(last["status"], "denied", "{out}");
    assert!(
        last["reason"]
            .as_str()
            .unwrap()
            .contains("limit for actions"),
        "{out}"
    );
    // The model heard it.
    let turn = h.chat.calls().last().cloned().unwrap();
    assert!(turn.prompt.contains("limit for actions"), "{}", turn.prompt);
}
