//! A Tamma AI run that pauses for the person's answer is never a silent wait: the
//! Orchestrator says so in the chat, once per cloud run (not once per wait), also across a
//! restart (benchmark 2026-12-14: a full run sat at "plan" for ten minutes with its question
//! visible only in Settings).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use rusqlite::{params, Connection};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tamma_workflows::{engine::WorkflowRow, service::CloudPlanner, Result, Workflows};

/// A cloud host answering a fixed list of statuses. Once the list is used up the daemon is
/// stopping, so the drive ends and leaves the run to a later drive.
struct Script {
    statuses: Mutex<VecDeque<&'static str>>,
    ids: Mutex<VecDeque<&'static str>>,
    started: Mutex<Option<WorkflowRow>>,
    polled: Mutex<Vec<String>>,
}

impl Script {
    fn new(statuses: &[&'static str], ids: &[&'static str]) -> Arc<Self> {
        Arc::new(Script {
            statuses: Mutex::new(statuses.iter().copied().collect()),
            ids: Mutex::new(ids.iter().copied().collect()),
            started: Mutex::new(None),
            polled: Mutex::new(Vec::new()),
        })
    }
}

impl CloudPlanner for Script {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        *self.started.lock().unwrap() = Some(row.clone());
        Ok(self
            .ids
            .lock()
            .unwrap()
            .pop_front()
            .expect("an unexpected cloud start")
            .to_owned())
    }
    fn status(&self, run_id: &str) -> Result<String> {
        self.polled.lock().unwrap().push(run_id.to_owned());
        match self.statuses.lock().unwrap().pop_front() {
            Some(s) => Ok(s.to_owned()),
            None => Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                tamma_workflows::ports::DAEMON_STOPPING,
                "Restart",
            )),
        }
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

fn start(h: &common::Harness, repo: &std::path::Path, cloud: Arc<Script>) -> (Workflows, String) {
    let wf = h.open();
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let _ = wf.workflow_start(
        json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
            "project_id":"shop","brief":"Add the invoice export.","test_command":["cargo","test"]}),
        "local:test",
    );
    let id = cloud
        .started
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .workflow_id
        .clone();
    (wf, id)
}

/// The waiting notices, from the store (the source of truth) and as announced.
fn notices(h: &common::Harness) -> Vec<String> {
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT correlation_id FROM orc_messages
             WHERE kind = 'tamma_ai.waiting' AND channel = 'chat' ORDER BY seq",
        )
        .unwrap();
    let stored: Vec<String> = stmt
        .query_map(params![], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let announced: Vec<String> = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|m| m["kind"] == "tamma_ai.waiting")
        .map(|m| m["runId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(stored, announced);
    stored
}

#[test]
fn a_tamma_ai_run_waiting_for_the_person_is_said_once_in_the_chat() {
    let (h, repo) = common::Harness::new().with_git();
    let cloud = Script::new(
        &[
            "running",
            "awaiting_human",
            "awaiting_human",
            "awaiting_human",
            "completed",
        ],
        &["server-run"],
    );
    let _ = start(&h, &repo, cloud);
    assert_eq!(notices(&h), ["server-run"]);
    let waiting: Vec<_> = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|m| m["kind"] == "tamma_ai.waiting")
        .collect();
    assert_eq!(waiting[0]["projectId"], "shop");
    let text = waiting[0]["text"].as_str().unwrap();
    assert!(text.contains("waiting for your answer"), "{text}");
    // The app shows the question under this message, answerable in the thread (cmp8).
    assert!(text.contains("Its question is below"), "{text}");
    assert!(text.contains("Runs waiting on an answer"), "{text}");
}

#[test]
fn a_second_question_in_the_same_run_posts_nothing_new() {
    let (h, repo) = common::Harness::new().with_git();
    let cloud = Script::new(
        &["awaiting_human", "running", "awaiting_human", "completed"],
        &["server-run"],
    );
    let _ = start(&h, &repo, cloud);
    assert_eq!(notices(&h), ["server-run"]);
}

#[test]
fn a_redrive_after_a_restart_does_not_say_it_again() {
    let (h, repo) = common::Harness::new().with_git();
    // The first drive sees the wait, then the daemon stops while the run still waits.
    let first = Script::new(&["awaiting_human", "awaiting_human"], &["server-run"]);
    let (wf, workflow_id) = start(&h, &repo, first.clone());
    assert_eq!(notices(&h), ["server-run"]);
    drop(wf);
    // Reopened, the same run is polled again and still waits: no second notice.
    let next = h.open();
    let again = Script::new(&["awaiting_human", "awaiting_human", "completed"], &[]);
    next.set_cloud_planner(again.clone());
    let _ = next.drive(&workflow_id);
    assert!(
        again
            .polled
            .lock()
            .unwrap()
            .iter()
            .all(|id| id == "server-run"),
        "the redrive polls the recorded run"
    );
    assert!(!again.polled.lock().unwrap().is_empty());
    assert_eq!(notices(&h), ["server-run"]);
}

#[test]
fn a_new_cloud_run_says_it_again() {
    let (h, repo) = common::Harness::new().with_git();
    // The first run expires on the server; the work continues in a fresh run that waits too.
    let cloud = Script::new(
        &["awaiting_human", "expired", "awaiting_human", "completed"],
        &["run-1", "run-2"],
    );
    let _ = start(&h, &repo, cloud);
    assert_eq!(notices(&h), ["run-1", "run-2"]);
}

#[test]
fn a_tamma_ai_run_that_never_waits_posts_no_waiting_notice() {
    let (h, repo) = common::Harness::new().with_git();
    let _ = start(
        &h,
        &repo,
        Script::new(&["running", "completed"], &["server-run"]),
    );
    assert!(notices(&h).is_empty());
}
