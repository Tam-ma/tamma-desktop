//! Work until done (v0.1.43 benchmark, tabby-currency): a run's plan review failed because the
//! reviewer's model was unavailable. The run failed, the Orchestrator's wake-up turn spent its
//! actions on lookups and a refused account switch, said "I reached the limit for actions in
//! this reply", and nothing resumed the run until the person pressed "Continue".
//!
//! A run that stops for a reason Tamma recovers from (a provider or model error) is now
//! continued by Tamma itself, a bounded number of times per step. At the bound, or when no
//! account can run the step, the run stops and the person is told why.
#![allow(clippy::disallowed_types)]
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

/// A provider failure Tamma could not put a kind on.
fn provider_error() -> Scripted {
    fail(Some("unknown"), "Upstream request failed: internal error.")
}

/// A provider turn that failed with `reason` (`None`: a provider failure with no kind).
fn fail(reason: Option<&str>, message: &str) -> Scripted {
    Scripted::Fail(PortError {
        reason: reason.map(str::to_owned),
        ..PortError::fatal(message)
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

fn failed_wakes(h: &Harness) -> Vec<Value> {
    messages(h, "trigger")
        .into_iter()
        .filter(|(k, _)| k == "run.failed")
        .map(|(_, b)| b)
        .collect()
}

fn resumed_by(h: &Harness) -> Vec<String> {
    h.events_of("WORKFLOW.RUN.RESUMED")
        .iter()
        .map(|e| e["resumed_by"].as_str().unwrap().to_owned())
        .collect()
}

fn opened(h: &Harness) -> Workflows {
    let wf = h.open();
    recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf
}

#[test]
fn a_run_that_fails_once_for_a_provider_error_continues_by_itself_to_the_end() {
    for (reason, why) in [
        (Some("unknown"), "its AI provider returned an error"),
        (Some("unavailable"), "its AI provider was unavailable"),
        (Some("rate_limited"), "its AI provider was rate limited"),
        (None, "its AI provider returned an error"),
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = opened(&h);
        h.agent.push(
            DocumentTypeKey::Review,
            fail(reason, "Upstream request failed: internal error"),
        );

        let run = start(&wf, &repo);

        // No person action: the run reached its end.
        common::assert_ended(&run);
        assert_eq!(h.events_of("WORKFLOW.RUN.FAILED").len(), 1, "{reason:?}");
        assert_eq!(resumed_by(&h), [AUTO_CONTINUE_PRINCIPAL], "{reason:?}");
        // The Orchestrator is not asked to pick it up: Tamma already did.
        assert!(failed_wakes(&h).is_empty(), "{reason:?}");
        // The thread says why in Tamma's words: no provider text, no checkpoint id.
        let said = notes(&h, "run.auto_continued");
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(
            said[0],
            format!(
                "The plan step stopped because {why}. Tamma is continuing the run by itself (try 1 of {AUTO_CONTINUE_LIMIT})."
            )
        );
    }
}

#[test]
fn a_model_the_account_cannot_use_is_not_asked_for_again() {
    // The hub already moved past every account that could not use the model; running the
    // step again would ask the same account for the same model.
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let woken = recording_waker(&wf);
    project_folder(&wf, &repo);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push(
        DocumentTypeKey::Review,
        fail(
            Some("model_unavailable"),
            "Upstream request failed: Model is unavailable.",
        ),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    assert!(h.events_of("WORKFLOW.RUN.RESUMED").is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
    assert_eq!(
        woken.lock().unwrap().len(),
        1,
        "the Orchestrator is woken to fix the cause"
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
        h.agent.push(DocumentTypeKey::Review, provider_error());
    }

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    let limit = usize::try_from(AUTO_CONTINUE_LIMIT).unwrap();
    assert_eq!(h.events_of("WORKFLOW.RUN.RESUMED").len(), limit);
    assert_eq!(h.events_of("WORKFLOW.RUN.FAILED").len(), limit + 1);
    assert_eq!(notes(&h, "run.auto_continued").len(), limit);
    // The person is told, in the thread, why Tamma stopped.
    assert_eq!(
        notes(&h, "run.stopped"),
        [format!(
            "The plan step has stopped {} times since you last wrote; this time its AI provider returned an error. Tamma stopped trying by itself after {limit} tries. Tell Tamma how to go on, or press Continue to try again.",
            limit + 1
        )]
    );
    // The Orchestrator is woken to tell the person, and may not resume the run itself.
    let wakes = failed_wakes(&h);
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0]["workflow_id"], run["workflow_id"]);
    assert_eq!(wakes[0]["must_ask"], true, "{}", wakes[0]);
    assert_eq!(woken.lock().unwrap().len(), 1);
    let wake = woken.lock().unwrap()[0].1.clone();
    h.chat.push(reply(
        "Resuming it.",
        &[(
            "workflow.resume",
            json!({"workflow_id": run["workflow_id"]}),
        )],
    ));
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "denied", "{out}");
    assert_eq!(h.events_of("WORKFLOW.RUN.RESUMED").len(), limit);
}

#[test]
fn no_account_for_the_step_stops_at_once_and_says_why() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    h.agent.push(
        DocumentTypeKey::Review,
        fail(
            Some("provider_turn.no_ready_provider"),
            "No AI provider is ready yet.",
        ),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    assert!(resumed_by(&h).is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
    let stopped = notes(&h, "run.stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert!(stopped[0].contains("No account can run"), "{}", stopped[0]);
    assert_eq!(failed_wakes(&h)[0]["must_ask"], true);
}

/// Only a much weaker model is left for the step (#540): the run stops at once and the person
/// is asked. Tamma never continues it by itself, and the Orchestrator may not resume it.
#[test]
fn only_a_weaker_model_left_stops_at_once_and_asks_the_person() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    let woken = recording_waker(&wf);
    h.agent.push(
        DocumentTypeKey::Review,
        fail(
            Some(tamma_workflows::ports::WEAKER_MODEL_ONLY),
            "Only a much weaker model is left in chain `c`.",
        ),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    assert!(resumed_by(&h).is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
    let stopped = notes(&h, "run.stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert!(
        stopped[0].contains("Only a much weaker model is left for the"),
        "{}",
        stopped[0]
    );
    let wakes = failed_wakes(&h);
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0]["must_ask"], true, "{}", wakes[0]);
    // The Orchestrator's wake-up turn may not resume the run: the person decides.
    let wake = woken.lock().unwrap()[0].1.clone();
    h.chat.push(reply(
        "Resuming it.",
        &[(
            "workflow.resume",
            json!({"workflow_id": run["workflow_id"]}),
        )],
    ));
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "denied", "{out}");
    assert!(h.events_of("WORKFLOW.RUN.RESUMED").is_empty());
}

/// The step's prompt fits no available model's window (#540): the run stops at once with the
/// hub's words (tokens needed, the largest window, what to do), never continued by Tamma and
/// never with reset-credit advice.
#[test]
fn a_prompt_too_big_for_every_model_stops_at_once_with_the_hub_words() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    let words = "The prompt needs about 20000 tokens but the largest available model in chain `c` holds 8192: shorten the prompt or rank a larger-window model by name in Settings → AI accounts → Roles. `ollama` (needs about 20000 tokens; window 8192).";
    h.agent.push(
        DocumentTypeKey::Review,
        fail(Some(tamma_workflows::ports::CONTEXT_TOO_SMALL), words),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    assert!(resumed_by(&h).is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
    let stopped = notes(&h, "run.stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert!(
        stopped[0].contains("Tamma stopped the run at the"),
        "{}",
        stopped[0]
    );
    assert!(
        stopped[0].contains("needs about 20000 tokens"),
        "{}",
        stopped[0]
    );
    assert!(!stopped[0].contains("Redeem"), "{}", stopped[0]);
    assert_eq!(failed_wakes(&h)[0]["must_ask"], true);
}

#[test]
fn workflow_not_available_stops_at_once_with_must_ask_wake() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    h.agent.push(
        DocumentTypeKey::Review,
        fail(
            Some(tamma_workflows::inputs::WORKFLOW_NOT_AVAILABLE),
            tamma_workflows::inputs::WORKFLOW_NOT_AVAILABLE_MESSAGE,
        ),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    assert!(resumed_by(&h).is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
    let stopped = notes(&h, "run.stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!(stopped[0], "This flow is not available yet.");
    let wakes = failed_wakes(&h);
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert_eq!(wakes[0]["must_ask"], true);
    assert!(
        wakes[0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Do not resume or start it again"),
        "{wakes:?}"
    );
}

/// Failures running the step again would not fix go to the Orchestrator as before: a turn
/// that failed for one account's usage (the hub already failed over), and an error about the
/// request itself.
#[test]
fn quota_and_request_errors_are_not_continued_by_tamma() {
    for (reason, message) in [
        (Some("quota_exhausted"), "Weekly limit reached."),
        (
            Some("unknown"),
            "HTTP 400: invalid_request_error: messages.0.content is empty",
        ),
        (Some("unknown"), "HTTP 404: model not found"),
        (None, "HTTP 422: unprocessable request body"),
        // #514 gives a request error its own reason.
        (Some("invalid_request"), "HTTP 400: max_tokens is too large"),
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = opened(&h);
        h.agent.push(DocumentTypeKey::Review, fail(reason, message));

        let run = start(&wf, &repo);

        assert_eq!(run["status"], "failed", "{message}: {run}");
        assert!(resumed_by(&h).is_empty(), "{message}");
        assert!(notes(&h, "run.auto_continued").is_empty(), "{message}");
        let wakes = failed_wakes(&h);
        assert_eq!(wakes.len(), 1, "{message}");
        assert_eq!(wakes[0]["must_ask"], false, "{message}");
    }
}

/// Every account out of usage is a wait for a reset, never a failure Tamma retries.
#[test]
fn a_step_waiting_for_limits_waits_and_is_not_continued() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    h.agent.push(
        DocumentTypeKey::Review,
        Scripted::Fail(PortError::waiting_for_limits(
            &json!({"resumes_at_ms": 4_102_444_800_000_i64, "accounts": []}),
        )),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "waiting", "{run}");
    assert!(h.events_of("WORKFLOW.RUN.FAILED").is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
}

/// A step that changes the checkout whose turn may have done something is not run again
/// without a person, as in failure triage; with a clean outcome it is continued.
#[test]
fn a_mutating_step_is_continued_only_when_its_outcome_is_known() {
    for (outcome_unknown, continued) in [(true, false), (false, true)] {
        let (h, repo) = Harness::new().with_git();
        let wf = opened(&h);
        h.implementer.fail_next(PortError {
            reason: Some("unavailable".into()),
            outcome_unknown,
            ..PortError::retryable("The provider stopped mid-turn.")
        });

        let run = start(&wf, &repo);

        if continued {
            common::assert_ended(&run);
            assert_eq!(resumed_by(&h), [AUTO_CONTINUE_PRINCIPAL]);
            assert!(failed_wakes(&h).is_empty());
        } else {
            assert_eq!(run["status"], "failed", "{run}");
            assert!(resumed_by(&h).is_empty());
            assert!(notes(&h, "run.auto_continued").is_empty());
            assert_eq!(failed_wakes(&h)[0]["must_ask"], false);
        }
    }
}

/// Until the automation tutorial is finished, Tamma starts nothing by itself: the failure
/// waits for the Orchestrator like any other.
#[test]
fn before_the_tutorial_is_finished_the_run_is_not_continued() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push(DocumentTypeKey::Findings, provider_error());

    // Until then Tamma asks before every step: the person allows each one.
    let mut run = start(&wf, &repo);
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    while run["status"] == "waiting" {
        let task = common::pending_task(&wf, &id);
        common::respond(&wf, &task, "accept", json!({}));
        run = common::status(&wf, &id);
    }

    assert_eq!(run["status"], "failed", "{run}");
    assert!(resumed_by(&h).is_empty());
    assert!(notes(&h, "run.auto_continued").is_empty());
    assert_eq!(failed_wakes(&h).len(), 1);
}

/// The daemon stops after the failure is recorded and before Tamma resumes the run.
fn stopped_before_the_resume(h: &Harness, repo: &std::path::Path) -> String {
    let wf = opened(h);
    h.agent.push(DocumentTypeKey::Review, provider_error());
    h.faults.arm("workflow.auto_continue.before_resume", 1);
    let err = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "project_id": "proj",
                   "repo_path": repo, "test_command": ["true"]}),
            ORC,
        )
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
    let id = h.events_of("WORKFLOW.RUN.FAILED")[0]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(common::status(&wf, &id)["status"], "failed");
    id
}

#[test]
fn a_restart_between_the_failure_and_the_resume_still_continues_the_run() {
    let (h, repo) = Harness::new().with_git();
    let id = stopped_before_the_resume(&h, &repo);

    let wf = opened(&h);
    wf.recover().unwrap();

    common::assert_ended(&common::status(&wf, &id));
    assert_eq!(resumed_by(&h), [AUTO_CONTINUE_PRINCIPAL]);
    assert!(failed_wakes(&h).is_empty());
}

#[test]
fn a_cancel_before_tamma_resumes_the_run_wins() {
    let (h, repo) = Harness::new().with_git();
    let id = stopped_before_the_resume(&h, &repo);
    let wf = opened(&h);
    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();

    wf.recover().unwrap();

    assert_eq!(common::status(&wf, &id)["status"], "cancelled");
    assert!(resumed_by(&h).is_empty());
}

#[test]
fn a_persons_resume_before_tamma_resumes_the_run_is_the_only_resume() {
    let (h, repo) = Harness::new().with_git();
    let id = stopped_before_the_resume(&h, &repo);
    let wf = opened(&h);
    wf.workflow_resume(json!({"workflow_id": id}), "local:test")
        .unwrap();

    wf.recover().unwrap();

    common::assert_ended(&common::status(&wf, &id));
    assert_eq!(resumed_by(&h), ["local:test"]);
}

/// Removing the failed run's checkout fails (files locked): the recorded failure keeps
/// Tamma's mark, so the run is still continued.
#[test]
fn a_cleanup_that_fails_still_continues_the_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    h.agent.push(DocumentTypeKey::Review, provider_error());
    h.faults.arm("workflow.failed.remove", 1);

    let run = start(&wf, &repo);

    assert_eq!(h.faults.remaining("workflow.failed.remove"), 0);
    common::assert_ended(&run);
    assert_eq!(resumed_by(&h), [AUTO_CONTINUE_PRINCIPAL]);
    assert!(failed_wakes(&h).is_empty());
}

/// The resume itself fails: the run stays failed, the thread says Tamma stopped, and the
/// Orchestrator is woken to fix the cause instead of the run sitting silent.
#[test]
fn a_resume_that_fails_stops_the_run_out_loud() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let woken = recording_waker(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push(DocumentTypeKey::Review, provider_error());
    h.faults.arm("workflow.auto_continue.resume", 1);

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    assert!(resumed_by(&h).is_empty());
    assert_eq!(
        notes(&h, "run.stopped"),
        ["Tamma could not continue the plan step by itself, so the run stopped. Tamma is looking at why."]
    );
    let wakes = failed_wakes(&h);
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0]["must_ask"], false);
    // The Orchestrator reads why, as data.
    let text = wakes[0]["text"].as_str().unwrap();
    assert!(
        text.contains("injected fault at workflow.auto_continue.resume"),
        "{text}"
    );
    assert!(text.contains("<untrusted_issue_data>"), "{text}");
    assert_eq!(woken.lock().unwrap().len(), 1);
    // Nothing is left for a restart to resume.
    drop(wf);
    let wf = opened(&h);
    wf.recover().unwrap();
    assert_eq!(
        common::status(&wf, run["workflow_id"].as_str().unwrap())["status"],
        "failed"
    );
    assert!(resumed_by(&h).is_empty());
}

fn project_folder(wf: &Workflows, repo: &std::path::Path) {
    let folder = repo.to_path_buf();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
}

fn reply(text: &str, calls: &[(&str, Value)]) -> ChatReply {
    ChatReply {
        models: Default::default(),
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
            // Not status-shaped: "Why did it stop?" now routes to the status-answer flow
            // (D15-26), which only answers. This request asks for an action after lookups.
            json!({"text": "Get it running again.", "project_id": "proj"}),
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

/// The project's own Git settings name programs only the person can allow: a run that stops
/// there says so, on the run and to the Orchestrator, which doesn't start it again.
#[test]
fn a_run_stopped_for_the_projects_git_programs_says_why_and_waits_for_the_person() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    let code = tamma_git::error::REPOSITORY_PROGRAMS_CODE;
    h.agent.push(
        DocumentTypeKey::Review,
        fail(Some(code), tamma_git::error::REPOSITORY_PROGRAMS),
    );

    let run = start(&wf, &repo);

    assert_eq!(run["status"], "failed", "{run}");
    let ended = &run["completion_check"]["checks"][0];
    assert_eq!(ended["code"], code, "{ended}");
    assert!(ended["reason"]
        .as_str()
        .unwrap()
        .contains("Settings → Projects"));
    assert!(resumed_by(&h).is_empty());
    let stopped = notes(&h, "run.stopped");
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert!(stopped[0].contains("Settings → Projects"), "{}", stopped[0]);
    assert_eq!(failed_wakes(&h)[0]["must_ask"], true);
}

/// Named from the start, the question comes before any work: no run is made.
#[test]
fn a_start_is_refused_while_the_question_about_git_programs_is_open() {
    let (h, repo) = Harness::new().with_git();
    let wf = opened(&h);
    let git = tamma_git::Git::system().unwrap();
    let set = |args: &[&str]| git.cmd(&repo).args(args.to_vec()).run().unwrap();
    set(&["config", "filter.own.clean", "cat"]);
    for _ in 0..2 {
        let refused = wf
            .workflow_start(
                json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7",
                    "project_id": "proj", "repo_path": repo, "title": "Add greeting",
                    "test_command": ["cargo", "test"]}),
                "local:test",
            )
            .unwrap_err();
        assert_eq!(
            refused.stable_code(),
            Some(tamma_git::error::REPOSITORY_PROGRAMS_CODE)
        );
        assert!(!refused.message.contains("filter.own"));
    }
    assert!(notes(&h, "run.stopped").is_empty());
    set(&["config", "--unset", "filter.own.clean"]);
    assert_eq!(start(&wf, &repo)["definition_id"], "adl.issue-to-pr");
}
