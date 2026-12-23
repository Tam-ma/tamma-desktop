//! A Tamma AI run that Tamma's stop left `interrupted` is picked up again after the restart:
//! the engine keeps the same run whether the cell could be asked now, later, or not while
//! Tamma stops again, and never starts a fresh run in its place.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use serde_json::json;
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
