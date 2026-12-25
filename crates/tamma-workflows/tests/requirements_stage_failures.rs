//! Review of #897: how a requirements run that keeps failing tells the person. No account left
//! stops the work run at once with every account listed; generic failures pause it, say so in
//! the chat and try again after a real delay; a reply sent back for revision is not a failure.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use common::*;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use tamma_workflows::ports::PortError;
use tamma_workflows::prompt_wait::PromptStoreLink;
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::Workflows;

enum Reply {
    Text(String),
    Fail(PortError),
}

#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    /// Once the script runs out: fail every turn with this (else the stage's normal reply).
    then_fail: Mutex<Option<PortError>>,
    turns: Mutex<Vec<String>>,
    /// Per turn, whether the hub (when given) still set account `a` aside.
    hub: Mutex<Option<Arc<tamma_providers::ProviderHub>>>,
    a_set_aside: Mutex<Vec<bool>>,
}

impl std::fmt::Debug for Script {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Script")
    }
}

fn reply_for(stage: &str) -> Value {
    match stage {
        "assess" => {
            json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.", "ambiguities": []})
        }
        "write" => json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV."},
        ], "summary": "Invoice export for admins.", "outOfScope": [], "assumptions": []}),
        _ => json!({}),
    }
}

impl RequirementsModel for Script {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        self.turns.lock().unwrap().push(turn.stage.clone());
        if let Some(hub) = self.hub.lock().unwrap().as_ref() {
            let a = &hub.quota_snapshot(Some("a")).unwrap()["accounts"][0];
            self.a_set_aside
                .lock()
                .unwrap()
                .push(a["status"] == "cannot_run");
        }
        match self.replies.lock().unwrap().pop_front() {
            Some(Reply::Text(t)) => return Ok(t),
            Some(Reply::Fail(e)) => return Err(e),
            None => {}
        }
        if let Some(e) = self.then_fail.lock().unwrap().clone() {
            return Err(e);
        }
        Ok(reply_for(&turn.stage).to_string())
    }
}

fn generic_failure() -> PortError {
    PortError {
        reason: None,
        message: "the model process exited with status 1".into(),
        retryable: false,
        outcome_unknown: false,
        data: None,
    }
}

fn open(h: &Harness, script: &Arc<Script>) -> Workflows {
    open_with_hub(h, script, None)
}

fn open_with_hub(
    h: &Harness,
    script: &Arc<Script>,
    hub: Option<Arc<tamma_providers::ProviderHub>>,
) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.hub = hub;
    cfg.ports.requirements = script.clone();
    cfg.requirements.gate_work = true;
    let events = h.events.clone();
    let wf = Workflows::open(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    wf
}

fn start(wf: &Workflows) -> String {
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Invoice export",
                "brief": "Export invoices as CSV", "input": {"original_request": "Export invoices as CSV"},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "local:test",
        )
        .unwrap();
    s["workflow_id"].as_str().unwrap().to_owned()
}

/// The chat notes Tamma posted, as `(kind, text)`.
fn chat_notes(h: &Harness) -> Vec<(String, String)> {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT kind, body FROM orc_messages
             WHERE channel = 'chat' AND direction = 'outbound' ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([], |r| {
        let body: String = r.get(1)?;
        let body: Value = serde_json::from_str(&body).unwrap();
        Ok((
            r.get::<_, String>(0)?,
            body["text"].as_str().unwrap_or_default().to_owned(),
        ))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// The requirements run of work run `work`.
fn req_row(wf: &Workflows, work: &str) -> Value {
    wf.requirements_list(json!({"open_only": false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == work)
        .cloned()
        .unwrap()
}

fn req_of(wf: &Workflows, work: &str) -> String {
    req_row(wf, work)["run_id"].as_str().unwrap().to_owned()
}

fn turns(script: &Script) -> usize {
    script.turns.lock().unwrap().len()
}

#[test]
fn no_account_left_stops_the_work_run_at_once_and_lists_every_account() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    let accounts = [json!({"account_id": "claude-hamza", "provider": "Claude",
        "name": "claude Hamza", "state": "cannot_run", "code": "billing_past_due",
        "resets_at_ms": null})];
    script
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Fail(PortError::no_account(&accounts)));
    let wf = open(&h, &script);
    let work = start(&wf);
    assert_eq!(turns(&script), 1, "not tried again");
    let run = status(&wf, &work);
    assert!(
        !matches!(run["status"].as_str(), Some("running" | "waiting")),
        "{run}"
    );
    let notes = chat_notes(&h);
    assert!(
        notes
            .iter()
            .any(|(k, t)| k == "run.stopped" && t.contains("claude Hamza (payment past due)")),
        "no run.stopped note lists the account ({} notes)",
        notes.len()
    );
    // The Desktop shows the list with the run's own next step (press Continue), not the chat
    // reply's "your message was saved".
    let listed: Vec<Value> = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|p| p["kind"] == "run.stopped")
        .collect();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["quota"]["hint"], "stopped");
}

#[test]
fn generic_stage_failures_pause_with_a_chat_note_and_retry_after_a_delay() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    *script.then_fail.lock().unwrap() = Some(generic_failure());
    let wf = open(&h, &script);
    let kicked = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let kicked = kicked.clone();
        wf.set_kicker(Arc::new(move |id: String| kicked.lock().unwrap().push(id)));
    }
    let work = start(&wf);
    let req = req_of(&wf, &work);
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 3, "three tries, then a pause");
    let run = status(&wf, &work);
    assert_eq!(run["status"], "waiting", "{run}");
    // A timed retry waits on no one: its stage works on, the same as a bookmarked
    // `cloud_backoff` wait's (cloud_delivery_round2.rs), so Desktop does not say "Waiting on you".
    assert_eq!(
        h.cloud_backoff_wait(&work),
        (json!("machine"), json!("running"), json!("machine"))
    );
    let notes = chat_notes(&h);
    assert!(
        notes
            .iter()
            .any(|(k, t)| k == "run.paused" && t.contains("tries again")),
        "never a silent pause: {notes:?}"
    );
    // Not before the delay.
    h.clock.advance(60_000);
    assert!(wf.backoff_tick().unwrap().is_empty());
    assert_eq!(turns(&script), 3);
    // After it, the work run resumes and drives its requirements step again.
    h.clock.advance(5 * 60_000);
    assert_eq!(wf.backoff_tick().unwrap(), vec![work.clone()]);
    kicked.lock().unwrap().clear();
    wf.drive(&work).unwrap();
    assert!(
        kicked.lock().unwrap().contains(&req),
        "{:?}",
        kicked.lock().unwrap()
    );
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 6, "retried after the delay");
    assert_eq!(status(&wf, &work)["status"], "waiting");
    // Working again: the next retry goes on with the requirements.
    *script.then_fail.lock().unwrap() = None;
    h.clock.advance(6 * 60_000);
    assert_eq!(wf.backoff_tick().unwrap(), vec![work.clone()]);
    wf.drive(&work).unwrap();
    wf.requirements_drive(&req).unwrap();
    assert!(turns(&script) > 6);
    assert_ne!(req_row(&wf, &work)["stage"], "assess");
}

#[test]
fn replies_sent_back_for_revision_are_not_failed_stages() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    for _ in 0..4 {
        script
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Text("Sure, here is my assessment in prose.".into()));
    }
    let wf = open(&h, &script);
    let work = start(&wf);
    // Four revisions, then a good reply: the run went on, never paused or stopped.
    assert!(turns(&script) >= 5, "{:?}", script.turns.lock().unwrap());
    let run = status(&wf, &work);
    assert!(
        matches!(
            run["status"].as_str(),
            Some("running" | "waiting" | "completed")
        ),
        "{run}"
    );
    let notes = chat_notes(&h);
    assert!(
        !notes
            .iter()
            .any(|(k, _)| k == "run.paused" || k == "run.stopped"),
        "{notes:?}"
    );
    let req = req_row(&wf, &work);
    assert_ne!(req["stage"], "assess", "{req}");
}

/// A work run with a kicker that only records what it was asked to drive.
fn open_recording(h: &Harness, script: &Arc<Script>) -> (Workflows, Arc<Mutex<Vec<String>>>) {
    let wf = open(h, script);
    let kicked = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let kicked = kicked.clone();
        wf.set_kicker(Arc::new(move |id: String| kicked.lock().unwrap().push(id)));
    }
    (wf, kicked)
}

fn paused_notes(h: &Harness) -> usize {
    chat_notes(h)
        .iter()
        .filter(|(k, _)| k == "run.paused")
        .count()
}

/// Review of #897 (rounds 2 and 3): while the step is paused, nothing but the delay or a
/// Continue (a resume of the work run) drives it again: not a plain drive of the work run (a
/// restart's recovery) and not a drive of the requirements run itself.
#[test]
fn a_paused_step_waits_out_its_delay_unless_the_person_continues() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    *script.then_fail.lock().unwrap() = Some(generic_failure());
    let (wf, kicked) = open_recording(&h, &script);
    let work = start(&wf);
    let req = req_of(&wf, &work);
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 3);
    kicked.lock().unwrap().clear();
    // A drive of the work run does not re-kick the paused step.
    let _ = wf.drive(&work);
    assert!(!kicked.lock().unwrap().contains(&req));
    // A drive of the requirements run (its rerun flag, a recovery) runs nothing.
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 3, "the pause holds");
    // A reopened runtime (a restart) keeps the pause.
    let reopened = open(&h, &script);
    reopened.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 3, "the pause holds across a restart");
    // Continue lifts it at once (and the run no longer waits out the delay).
    wf.workflow_resume(json!({"workflow_id": work}), "local:test")
        .unwrap();
    assert_eq!(
        wf.workflow_status(json!({"workflow_id": work})).unwrap()["status"],
        "running"
    );
    assert!(kicked.lock().unwrap().contains(&req));
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 6);
}

/// Replies that are never usable reach their own cap (8 in a row) and pause the same way.
#[test]
fn replies_never_usable_reach_their_cap_and_pause() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    for _ in 0..20 {
        script
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Text("Here is my assessment in prose.".into()));
    }
    let (wf, _) = open_recording(&h, &script);
    let work = start(&wf);
    let req = req_of(&wf, &work);
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 8, "the eighth unusable reply pauses");
    assert_eq!(paused_notes(&h), 1);
    assert_eq!(status(&wf, &work)["status"], "waiting");
}

/// Failed stages and replies sent back for revision in turn are one streak: the failures in it
/// still pause after three.
#[test]
fn alternating_failures_and_revisions_still_pause() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    for i in 0..20 {
        script.replies.lock().unwrap().push_back(if i % 2 == 0 {
            Reply::Fail(generic_failure())
        } else {
            Reply::Text("Not JSON.".into())
        });
    }
    let (wf, _) = open_recording(&h, &script);
    let work = start(&wf);
    let req = req_of(&wf, &work);
    wf.requirements_drive(&req).unwrap();
    assert_eq!(
        turns(&script),
        5,
        "failed, revised, failed, revised, failed: paused"
    );
    assert_eq!(paused_notes(&h), 1);
}

/// A step that fails every time it is tried again stops the run after three pauses, and says
/// why in the chat; nothing tries it again by itself after that.
#[test]
fn a_step_that_keeps_failing_stops_the_run_after_three_pauses() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    *script.then_fail.lock().unwrap() = Some(generic_failure());
    let (wf, _) = open_recording(&h, &script);
    let work = start(&wf);
    let req = req_of(&wf, &work);
    wf.requirements_drive(&req).unwrap();
    for pause in 1..=3 {
        assert_eq!(turns(&script), 3 * pause, "pause {pause}");
        assert_eq!(paused_notes(&h), pause);
        h.clock.advance(6 * 60_000);
        assert_eq!(
            wf.backoff_tick().unwrap(),
            vec![work.clone()],
            "pause {pause}"
        );
        let _ = wf.drive(&work);
        wf.requirements_drive(&req).unwrap();
    }
    assert_eq!(turns(&script), 12);
    assert_eq!(paused_notes(&h), 3, "no fourth pause");
    let notes = chat_notes(&h);
    assert!(
        notes
            .iter()
            .any(|(k, t)| k == "run.stopped" && t.contains("paused it 3 times")),
        "{notes:?}"
    );
    let run = status(&wf, &work);
    assert!(
        !matches!(run["status"].as_str(), Some("running" | "waiting")),
        "{run}"
    );
    // Nothing tries it again by itself.
    h.clock.advance(60 * 60_000);
    assert!(wf.backoff_tick().unwrap().is_empty());
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 12);
}

/// A Tamma reply in the chat that calls `calls`.
fn chat_reply(text: &str, calls: &[(&str, Value)]) -> tamma_workflows::ports::ChatReply {
    tamma_workflows::ports::ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls: calls
            .iter()
            .map(|(tool, args)| tamma_workflows::ports::ToolCall {
                tool: (*tool).into(),
                args: args.clone(),
            })
            .collect(),
        provider_instance_id: None,
        output_tokens: 1,
    }
}

/// The run stopped; the Orchestrator's wake-up turn asks the person in the chat, the person
/// writes "continue", and Tamma resumes the run with its own tool (`orc.tool.workflow.resume`).
fn continue_in_chat(h: &Harness, wf: &Workflows, work: &str) {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    // A stopped run wakes the Orchestrator, which asks the person in the chat.
    let wake: Option<String> = conn
        .query_row(
            "SELECT message_id FROM orc_messages WHERE project_id = 'proj'
               AND channel = 'trigger' AND kind = 'run.failed' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    if let Some(wake) = wake {
        h.chat.push(chat_reply(
            "The run stopped.",
            &[("chat.ask", json!({"question": "Shall I run it again?"}))],
        ));
        wf.orc_wake("proj", &wake).unwrap();
    }
    h.chat.push(chat_reply(
        "Continuing the run.",
        &[("workflow.resume", json!({"workflow_id": work}))],
    ));
    h.chat.push(chat_reply("It is running again.", &[]));
    let out = wf
        .orc_project_chat_from(
            json!({"text": "continue", "project_id": "proj"}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    // Nothing asked: the open requirements run holds the message and asks where it goes; the
    // person says it is for Tamma.
    let out = if out["requirements"]["route"] == "ask" {
        wf.requirements_route(
            json!({"run_id": out["requirements"]["run_id"], "message_id": out["message_id"],
                   "route": "new_request"}),
            "local:test",
        )
        .unwrap()["turn"]
            .clone()
    } else {
        out
    };
    let resumed: Vec<&Value> = out["tool_results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["tool"] == "workflow.resume")
        .collect();
    assert_eq!(resumed.len(), 1, "Tamma resumed the run with its tool");
    assert_ne!(resumed[0]["status"], "denied");
    assert_ne!(resumed[0]["status"], "failed");
}

/// Review of #897 (round 3): Desktop has no Continue button; the person types "continue" and
/// Tamma resumes the run with `orc.tool.workflow.resume`. That resume runs the stopped step
/// again (never a silent wait), whoever calls it, because Tamma itself stopped it.
#[test]
fn continuing_in_the_chat_runs_a_stopped_step_again() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    *script.then_fail.lock().unwrap() = Some(generic_failure());
    let (wf, kicked) = open_recording(&h, &script);
    let work = start(&wf);
    let req = req_of(&wf, &work);
    wf.requirements_drive(&req).unwrap();
    for _ in 0..3 {
        h.clock.advance(6 * 60_000);
        wf.backoff_tick().unwrap();
        let _ = wf.drive(&work);
        wf.requirements_drive(&req).unwrap();
    }
    assert_eq!(turns(&script), 12, "stopped after three pauses");
    kicked.lock().unwrap().clear();
    continue_in_chat(&h, &wf, &work);
    assert!(
        kicked.lock().unwrap().contains(&req),
        "the resume drove the stopped step again"
    );
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 15, "the step ran again (and paused anew)");
    assert_eq!(paused_notes(&h), 4, "the new pause is told, never silent");
}

/// Review of #897 (round 3): a run stopped because no account could take it, with an account
/// its own tool refused for billing. The person's "continue" lets that account be tried again
/// before the resumed step's first turn, so one Continue is enough.
#[test]
fn continuing_lifts_billing_refusals_before_the_first_turn() {
    let h = Harness::new();
    let (hub, _, factory) = scripted_hub_with_factory(&h.base);
    factory
        .account("a")
        .set_probe(Err(tamma_providers::driver::ProviderError::refused(
            tamma_providers::driver::ReasonCode::BillingPastDue,
            "Claude Code can't use your Claude subscription, usually because a payment is past due",
        )));
    let _ = hub.probe("a");
    assert_eq!(
        hub.quota_snapshot(Some("a")).unwrap()["accounts"][0]["status"],
        "cannot_run"
    );
    let script = Arc::new(Script::default());
    *script.hub.lock().unwrap() = Some(hub.clone());
    let accounts = [
        json!({"account_id": "a", "provider": "Claude", "name": "Tool",
        "state": "cannot_run", "code": "billing_past_due", "resets_at_ms": null}),
    ];
    script
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Fail(PortError::no_account(&accounts)));
    let wf = open_with_hub(&h, &script, Some(hub.clone()));
    let work = start(&wf);
    let req = req_of(&wf, &work);
    assert_eq!(turns(&script), 1);
    assert_eq!(*script.a_set_aside.lock().unwrap(), vec![true]);
    // From here each kick of the step records whether `a` is still set aside at that moment.
    let kicks: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
    {
        let (kicks, hub) = (kicks.clone(), hub.clone());
        wf.set_kicker(Arc::new(move |id: String| {
            let a = &hub.quota_snapshot(Some("a")).unwrap()["accounts"][0];
            kicks
                .lock()
                .unwrap()
                .push((id, a["status"] == "cannot_run"));
        }));
    }
    continue_in_chat(&h, &wf, &work);
    let kicked: Vec<bool> = kicks
        .lock()
        .unwrap()
        .iter()
        .filter(|(id, _)| *id == req)
        .map(|(_, aside)| *aside)
        .collect();
    assert!(!kicked.is_empty(), "the resume ran the step again");
    assert!(
        kicked.iter().all(|aside| !aside),
        "`a` was tried again before the step was kicked"
    );
    wf.requirements_drive(&req).unwrap();
    let seen = script.a_set_aside.lock().unwrap().clone();
    assert!(seen.len() >= 2, "the step ran again");
    assert!(!seen[1], "its first turn found `a` back");
}

/// Review of #897 (round 3): a work run already waiting on an account limit keeps that wait
/// when its requirements step pauses (never overwritten by the pause), and the chat is not
/// told it tries again by itself, since nothing would: it says to press Continue.
#[test]
fn a_pause_never_overwrites_a_limits_wait_and_says_how_to_go_on() {
    let h = Harness::new();
    let script = Arc::new(Script::default());
    *script.then_fail.lock().unwrap() = Some(generic_failure());
    let (wf, kicked) = open_recording(&h, &script);
    let work = start(&wf);
    let req = req_of(&wf, &work);
    let limits = json!({"limits": {"accounts": [{"id": "a"}]}});
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET status = 'waiting', escalation = ?2 WHERE workflow_id = ?1",
        rusqlite::params![work, limits.to_string()],
    )
    .unwrap();
    wf.requirements_drive(&req).unwrap();
    assert_eq!(turns(&script), 3, "three tries, then a pause");
    let escalation: String = db
        .query_row(
            "SELECT escalation FROM workflows WHERE workflow_id = ?1",
            [&work],
            |r| r.get(0),
        )
        .unwrap();
    let escalation: Value = serde_json::from_str(&escalation).unwrap();
    assert!(escalation.get("limits").is_some(), "the limits wait stays");
    assert!(escalation.get("cloud_backoff").is_none());
    let notes = chat_notes(&h);
    assert!(!notes.iter().any(|(_, t)| t.contains("tries again")));
    assert!(notes.iter().any(|(_, t)| t.contains("Press Continue")));
    // Review of #897 (round 4): and Continue does run it again, never a silent wait.
    kicked.lock().unwrap().clear();
    continue_in_chat(&h, &wf, &work);
    assert!(
        kicked.lock().unwrap().contains(&req),
        "Continue drove the paused step again"
    );
    wf.requirements_drive(&req).unwrap();
    assert!(turns(&script) > 3, "the step ran again");
}

/// A request made while Tamma's prompts download: its requirements wait for the stage's prompt
/// (never a turn without it, as before this change), with no error, and the chat says why once
/// the store answered; then they go on by themselves when it comes, as a request made with the
/// prompts here does.
#[test]
fn requirements_started_during_the_download_wait_then_go_on_by_themselves() {
    // Every requirements stage's prompt, and the role's `_system` sent with each.
    let keys = [
        "product_owner/score-ambiguity",
        "product_owner/clarify-requirements",
        "product_owner/incorporate-answers",
        "product_owner/define-acceptance-criteria",
        "product_owner/_system",
    ];
    // The same request with the prompts here: the turns it takes.
    let (here, expected) = {
        let h = Harness::new();
        let script = Arc::new(Script::default());
        let wf = open(&h, &script);
        let kicks = record_kicks(&wf);
        DownloadingStore::install(&wf, &[]);
        let work = start(&wf);
        drive_kicked(&wf, &kicks);
        let req = req_of(&wf, &work);
        let state = wf.requirements_get(json!({"run_id": req})).unwrap();
        let turns = script.turns.lock().unwrap().clone();
        (state["status"].clone(), turns)
    };
    assert_ne!(expected, Vec::<String>::new());

    let h = Harness::new();
    let script = Arc::new(Script::default());
    let wf = open(&h, &script);
    let kicks = record_kicks(&wf);
    let store = DownloadingStore::install(&wf, &keys);
    let work = start(&wf);
    drive_kicked(&wf, &kicks);
    assert_eq!(turns(&script), 0, "no requirements turn without its prompt");
    let req = req_of(&wf, &work);
    let state = wf.requirements_get(json!({"run_id": req})).unwrap();
    assert_eq!(state["status"], "active", "phase: {}", state["phase"]);
    assert!(state["last_error"].is_null(), "status: {}", state["status"]);
    assert!(wf.waits_for_prompts());
    assert_eq!(prompt_lines(&h), Vec::<(String, String)>::new());
    let said = [(
        "prompts.downloading".to_owned(),
        PromptStoreLink::Downloading.text().to_owned(),
    )];
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    assert_eq!(prompt_lines(&h), said);

    store.arrive(&wf, &keys);
    assert_eq!(drive_kicked(&wf, &kicks)[0], req);
    assert_eq!(*script.turns.lock().unwrap(), expected);
    let state = wf.requirements_get(json!({"run_id": req})).unwrap();
    assert_eq!(state["status"], here, "phase: {}", state["phase"]);
    assert!(state["last_error"].is_null(), "status: {}", state["status"]);
    assert!(!wf.waits_for_prompts());
    // Nothing more is said when it goes on.
    assert_eq!(prompt_lines(&h), said);
}
