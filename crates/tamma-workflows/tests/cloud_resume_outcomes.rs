//! A Tamma AI run that Tamma's stop left `interrupted` is picked up again after the restart:
//! the engine keeps the same run whether the cell could be asked now, later, or not while
//! Tamma stops again, and never starts a fresh run in its place.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tamma_workflows::{
    engine::WorkflowRow,
    service::{CloudPlanner, CloudResume},
    Result, WorkflowError, Workflows,
};

#[derive(Default)]
struct Started(Mutex<Option<String>>);

impl CloudPlanner for Started {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        *self.0.lock().unwrap() = Some(row.workflow_id.clone());
        Ok("server-run".into())
    }
    fn status(&self, _: &str) -> Result<String> {
        Err(stopping())
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

fn stopping() -> WorkflowError {
    WorkflowError::coded(
        tamma_core::ErrorCode::ShuttingDown,
        tamma_workflows::ports::DAEMON_STOPPING,
        "Restart after dispatch",
    )
}

/// The restarted app: the run stays `interrupted` until a resume says it went on, then the
/// cell escalates it (so the work stops there, before any delivery); a resume that says it
/// ended leaves the cell's end code.
struct Restarted {
    outcomes: Mutex<VecDeque<CloudResume>>,
    resumes: Mutex<u32>,
    went_on: Mutex<Option<bool>>,
}

impl Restarted {
    fn new(outcomes: impl IntoIterator<Item = CloudResume>) -> Arc<Self> {
        Arc::new(Self {
            outcomes: Mutex::new(outcomes.into_iter().collect()),
            resumes: Mutex::new(0),
            went_on: Mutex::new(None),
        })
    }
    fn resumes(&self) -> u32 {
        *self.resumes.lock().unwrap()
    }
}

impl CloudPlanner for Restarted {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, _: &WorkflowRow, _: &str) -> Result<String> {
        panic!("started a fresh run in place of the interrupted one")
    }
    fn status(&self, run_id: &str) -> Result<String> {
        assert_eq!(run_id, "server-run");
        match *self.went_on.lock().unwrap() {
            None => Ok("interrupted".into()),
            Some(true) => Ok("escalated".into()),
            Some(false) => Err(WorkflowError::coded(
                tamma_core::ErrorCode::InvalidRequest,
                "BRAIN.RUN_EXPIRED",
                "The run ran past its time limit.",
            )),
        }
    }
    fn cancel(&self, _: &str) -> Result<()> {
        panic!("cancelled the interrupted run")
    }
    fn resume(&self, _: &WorkflowRow, run_id: &str) -> Result<CloudResume> {
        assert_eq!(run_id, "server-run");
        *self.resumes.lock().unwrap() += 1;
        let next = self.outcomes.lock().unwrap().pop_front().unwrap();
        match &next {
            CloudResume::Resumed => *self.went_on.lock().unwrap() = Some(true),
            CloudResume::Ended { .. } => *self.went_on.lock().unwrap() = Some(false),
            _ => {}
        }
        Ok(next)
    }
}

/// A Tamma AI run that Tamma's stop interrupted after the cell took it.
fn interrupted() -> (common::Harness, String) {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let cloud = Arc::new(Started::default());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let paused = wf
        .workflow_start(
            json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
        "project_id":"shop","brief":"Add the invoice export.","test_command":["cargo","test"]}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(
        paused.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    let id = cloud.0.lock().unwrap().take().unwrap();
    (h, id)
}

fn chat_lines(h: &common::Harness) -> Vec<String> {
    h.events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e["kind"] == "tamma_ai.resumed")
        .map(|e| e["text"].as_str().unwrap().to_owned())
        .collect()
}

fn restarted(h: &common::Harness, planner: &Arc<Restarted>) -> Workflows {
    let next = h.open();
    next.set_cloud_planner(planner.clone());
    next
}

#[test]
fn a_cell_that_cannot_be_asked_now_is_asked_again_later_and_the_same_run_goes_on() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::Retry, CloudResume::Resumed]);
    let next = restarted(&h, &planner);
    assert_eq!(next.drive(&id).unwrap(), "waiting");
    assert_eq!(planner.resumes(), 1);
    let saved = common::status(&next, &id);
    assert_eq!(saved["outputs"]["cloud_binding"]["run_id"], "server-run");
    assert_eq!(saved["outputs"]["cloud_binding"]["resume_retries"], 1);
    assert!(chat_lines(&h).is_empty());

    // Not before the wait is over.
    assert!(!next.resume_cloud_backoff(&id).unwrap());
    h.clock.advance(1_000);
    assert!(next.resume_cloud_backoff(&id).unwrap());
    assert_eq!(next.drive(&id).unwrap(), "escalated");
    assert_eq!(planner.resumes(), 2);
    assert_eq!(
        chat_lines(&h),
        ["Tamma restarted, and this work went on from where it stopped."]
    );
}

#[test]
fn each_time_the_cell_cannot_be_asked_the_wait_before_asking_again_doubles() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::Retry, CloudResume::Retry, CloudResume::Resumed]);
    let next = restarted(&h, &planner);
    assert_eq!(next.drive(&id).unwrap(), "waiting");
    h.clock.advance(1_000);
    assert!(next.resume_cloud_backoff(&id).unwrap());
    assert_eq!(next.drive(&id).unwrap(), "waiting");
    let saved = common::status(&next, &id);
    assert_eq!(saved["outputs"]["cloud_binding"]["resume_retries"], 2);
    h.clock.advance(1_999);
    assert!(!next.resume_cloud_backoff(&id).unwrap());
    h.clock.advance(1);
    assert!(next.resume_cloud_backoff(&id).unwrap());
    assert_eq!(next.drive(&id).unwrap(), "escalated");
    assert_eq!(planner.resumes(), 3);
}

#[test]
fn a_resume_while_tamma_stops_again_leaves_the_same_run_for_the_next_restart() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::Stopping]);
    let next = restarted(&h, &planner);
    assert_eq!(
        next.drive(&id).unwrap_err().stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    let saved = common::status(&h.open(), &id);
    assert_eq!(saved["status"], "running");
    assert_eq!(saved["outputs"]["cloud_binding"]["run_id"], "server-run");
    assert!(chat_lines(&h).is_empty());

    let again = Restarted::new([CloudResume::Resumed]);
    assert_eq!(restarted(&h, &again).drive(&id).unwrap(), "escalated");
    assert_eq!(again.resumes(), 1);
}

#[test]
fn a_run_that_ran_past_its_time_while_tamma_was_stopped_says_so_in_the_chat() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::Ended {
        reason: "run_expired".into(),
    }]);
    let next = restarted(&h, &planner);
    let _ = next.drive(&id);
    assert_eq!(planner.resumes(), 1);
    assert_eq!(
        chat_lines(&h),
        ["Tamma restarted. This work ran past its time limit while Tamma was stopped, so it ended."]
    );
}

#[test]
fn a_run_the_cell_ended_for_another_reason_says_only_that_it_ended() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::Ended {
        reason: "policy_violation".into(),
    }]);
    let _ = restarted(&h, &planner).drive(&id);
    assert_eq!(
        chat_lines(&h),
        ["Tamma restarted. This work had ended while Tamma was stopped."]
    );
}

/// Sets the run's `cloud_resume` flow params, as a flow that bounds its resumes does.
fn set_cloud_resume(h: &common::Harness, id: &str, cloud_resume: Value) {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let changed = db
        .execute(
            "UPDATE workflows SET params = json_set(params, '$.cloud_resume', json(?2))
             WHERE workflow_id = ?1",
            rusqlite::params![id, cloud_resume.to_string()],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

/// Drives `id` while the cell cannot answer its resume, each time once the wait is over, until
/// the person is asked: how many tries that took.
fn tries_until_asked(h: &common::Harness, next: &Workflows, id: &str) -> usize {
    for tries in 1..=400 {
        let driven = next.drive(id).unwrap();
        if driven == "escalated" {
            return tries;
        }
        assert_eq!(driven, "waiting", "try {tries}");
        let due = common::status(next, id)["outputs"]["cloud_binding"]["retry_after_ms"]
            .as_i64()
            .unwrap();
        h.clock.advance(due - h.clock_now());
        assert!(next.resume_cloud_backoff(id).unwrap(), "try {tries}");
    }
    panic!("the person was never asked");
}

fn cell_unavailable(n: usize) -> Vec<CloudResume> {
    vec![CloudResume::CellUnavailable; n]
}

fn escalation(next: &Workflows, id: &str) -> Value {
    let saved = common::status(next, id);
    assert_eq!(saved["status"], "escalated", "{saved}");
    saved["escalation"].clone()
}

/// A cell that cannot answer the resume, as often in a row as the flow allows, asks the
/// person: the run is neither started afresh nor left to try for ever.
#[test]
fn a_cell_that_cannot_answer_as_often_as_the_flow_allows_asks_the_person() {
    let (h, id) = interrupted();
    set_cloud_resume(&h, &id, json!({"max_tries": 5}));
    let planner = Restarted::new(cell_unavailable(5));
    let next = restarted(&h, &planner);
    assert_eq!(tries_until_asked(&h, &next, &id), 5);
    assert_eq!(planner.resumes(), 5);
    let asked = escalation(&next, &id);
    assert_eq!(
        asked["reason_code"],
        tamma_workflows::engine::RESUME_TRIES_SPENT,
        "{asked}"
    );
    assert_eq!(asked["run_id"], "server-run", "{asked}");
    let said = h.events_of("WORKFLOW.RUN.ESCALATED");
    assert_eq!(
        said.last().unwrap()["reason_code"],
        tamma_workflows::engine::RESUME_TRIES_SPENT
    );
    assert!(chat_lines(&h).is_empty());
}

/// The flow bounds the tries within the code's floor and ceiling; with no number of its own
/// (none, or not a whole number) the default holds.
#[test]
fn the_flows_resume_tries_are_kept_between_three_and_three_hundred() {
    for (cloud_resume, tries) in [
        (None, 12),
        (Some(json!({"max_tries": "lots"})), 12),
        (Some(json!({"max_tries": 1})), 3),
        (Some(json!({"max_tries": 1000})), 300),
    ] {
        let (h, id) = interrupted();
        if let Some(cloud_resume) = &cloud_resume {
            set_cloud_resume(&h, &id, cloud_resume.clone());
        }
        let planner = Restarted::new(cell_unavailable(tries));
        let next = restarted(&h, &planner);
        assert_eq!(tries_until_asked(&h, &next, &id), tries, "{cloud_resume:?}");
    }
}

/// What this computer cannot do now (signed out, a refused seat) never counts: the run waits
/// for it however often, and goes on once it can.
#[test]
fn tries_this_computer_could_not_make_never_ask_the_person() {
    let (h, id) = interrupted();
    set_cloud_resume(&h, &id, json!({"max_tries": 3}));
    let mut outcomes = vec![CloudResume::CellUnavailable, CloudResume::CellUnavailable];
    outcomes.extend(vec![CloudResume::Retry; 6]);
    outcomes.push(CloudResume::Resumed);
    let planner = Restarted::new(outcomes);
    let next = restarted(&h, &planner);
    // Asked only once the run went on (the planner then escalates it itself, with no reason).
    assert_eq!(tries_until_asked(&h, &next, &id), 9);
    let asked = escalation(&next, &id);
    assert!(asked.get("reason_code").is_none(), "{asked}");
    assert_eq!(
        chat_lines(&h),
        ["Tamma restarted, and this work went on from where it stopped."]
    );
    // Once the cell answered, the tries are forgotten.
    let binding = common::status(&next, &id)["outputs"]["cloud_binding"].clone();
    assert!(binding.get("cell_resume_tries").is_none(), "{binding}");
    assert!(binding.get("resume_retries").is_none(), "{binding}");
}

/// A run another try already drives is left to it: nothing is said, nothing starts afresh.
#[test]
fn a_run_another_try_drives_is_left_to_it() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::AlreadyDriven]);
    let next = restarted(&h, &planner);
    assert_eq!(next.drive(&id).unwrap(), "running");
    assert_eq!(planner.resumes(), 1);
    assert!(chat_lines(&h).is_empty());
    assert!(h.events_of("WORKFLOW.RUN.ESCALATED").is_empty());
}

/// A run whose history the cell lost asks the person, saying why.
#[test]
fn a_run_nothing_tells_where_it_stopped_asks_the_person_saying_why() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::Escalated {
        reason: "history_incomplete".into(),
    }]);
    let next = restarted(&h, &planner);
    assert_eq!(next.drive(&id).unwrap(), "escalated");
    assert_eq!(escalation(&next, &id)["reason_code"], "history_incomplete");
    assert_eq!(
        h.events_of("WORKFLOW.RUN.ESCALATED").last().unwrap()["reason_code"],
        "history_incomplete"
    );
    assert!(chat_lines(&h).is_empty());
}
