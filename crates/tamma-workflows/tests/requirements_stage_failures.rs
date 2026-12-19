//! Review of #897: how a requirements run that keeps failing tells the person. No account left
//! stops the work run at once with every account listed; generic failures pause it, say so in
//! the chat and try again after a real delay; a reply sent back for revision is not a failure.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use common::*;
use serde_json::{json, Value};
use tamma_workflows::ports::PortError;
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
    let mut cfg = h.config();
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

/// Review of #897 (round 2): while the step is paused, nothing but the delay or the person's
/// own Continue drives it again: not a drive of the work run (a restart's recovery, the
/// Orchestrator's resume) and not a drive of the requirements run itself.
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
    // The person's own Continue lifts it at once.
    wf.person_resumed(&work).unwrap();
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
