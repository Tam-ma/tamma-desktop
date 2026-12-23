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
            CloudResume::Resumed | CloudResume::Finished => {
                *self.went_on.lock().unwrap() = Some(true)
            }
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

/// Between closing the load gate and cancelling the brain service, Tamma is already stopping:
/// a run read `interrupted` then is never asked to resume (no `respond {resume_state}`), its
/// drive ends `DAEMON_STOPPING`, and it stays bound for the restart.
#[test]
fn a_run_read_interrupted_while_tamma_stops_is_not_resumed_and_waits_for_the_restart() {
    let (h, id) = interrupted();
    let planner = Restarted::new([]);
    let next = restarted(&h, &planner);
    next.close_load_gate();
    assert_eq!(
        next.drive(&id).unwrap_err().stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    assert_eq!(planner.resumes(), 0);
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
    assert_eq!(saved["status"], "escalated");
    saved["escalation"].clone()
}

/// A cell that cannot answer the resume twelve times in a row (the code's floor until a flow
/// sets it, TAM-155) asks the person: the run is neither started afresh nor left to try for
/// ever.
#[test]
fn a_cell_that_cannot_answer_twelve_times_in_a_row_asks_the_person() {
    let (h, id) = interrupted();
    let planner = Restarted::new(cell_unavailable(12));
    let next = restarted(&h, &planner);
    assert_eq!(tries_until_asked(&h, &next, &id), 12);
    assert_eq!(planner.resumes(), 12);
    let asked = escalation(&next, &id);
    assert_eq!(
        asked["reason_code"],
        tamma_workflows::engine::RESUME_TRIES_SPENT,
    );
    assert_eq!(asked["run_id"], "server-run");
    let said = h.events_of("WORKFLOW.RUN.ESCALATED");
    assert_eq!(
        said.last().unwrap()["reason_code"],
        tamma_workflows::engine::RESUME_TRIES_SPENT
    );
    assert!(chat_lines(&h).is_empty());
}

/// A try that failed on this computer counts toward the same bound as one the cell could not
/// answer. When the last counted try failed here, the person is asked saying so
/// (`resume_failed_here`), not that Tamma AI did not answer.
#[test]
fn tries_that_failed_here_count_and_the_last_one_says_why() {
    for last_here in [false, true] {
        let (h, id) = interrupted();
        let mut outcomes = Vec::new();
        for i in 0..12 {
            outcomes.push(if (i % 2 == 0) != last_here {
                CloudResume::FailedHere
            } else {
                CloudResume::CellUnavailable
            });
        }
        let planner = Restarted::new(outcomes);
        let next = restarted(&h, &planner);
        assert_eq!(
            tries_until_asked(&h, &next, &id),
            12,
            "last here {last_here}"
        );
        assert_eq!(
            escalation(&next, &id)["reason_code"],
            if last_here {
                "resume_failed_here"
            } else {
                "resume_tries_spent"
            }
        );
    }
}

/// Once the cell answers, the tries are forgotten: the next run of failures counts from one.
#[test]
fn the_tries_are_forgotten_once_the_cell_answers() {
    let (h, id) = interrupted();
    let mut outcomes = cell_unavailable(11);
    outcomes.push(CloudResume::Resumed);
    let planner = Restarted::new(outcomes);
    let next = restarted(&h, &planner);
    for _ in 0..11 {
        assert_eq!(next.drive(&id).unwrap(), "waiting");
        let due = common::status(&next, &id)["outputs"]["cloud_binding"]["retry_after_ms"]
            .as_i64()
            .unwrap();
        h.clock.advance(due - h.clock_now());
        assert!(next.resume_cloud_backoff(&id).unwrap());
    }
    let binding = common::status(&next, &id)["outputs"]["cloud_binding"].clone();
    assert_eq!(binding["cell_resume_tries"], 11);
    // The cell answers and the run goes on (the planner then escalates it itself, with no
    // reason): nothing is left of the count.
    assert_eq!(next.drive(&id).unwrap(), "escalated");
    let binding = common::status(&next, &id)["outputs"]["cloud_binding"].clone();
    assert!(binding.get("cell_resume_tries").is_none());
    assert!(binding.get("resume_retries").is_none());
    assert!(escalation(&next, &id).get("reason_code").is_none());
}

/// What this computer cannot do now (signed out, a refused seat) never counts: the run waits
/// for it however often, and goes on once it can.
#[test]
fn tries_this_computer_could_not_make_never_ask_the_person() {
    let (h, id) = interrupted();
    let mut outcomes = cell_unavailable(11);
    outcomes.extend(vec![CloudResume::Retry; 6]);
    outcomes.push(CloudResume::Resumed);
    let planner = Restarted::new(outcomes);
    let next = restarted(&h, &planner);
    // Asked only once the run went on (the planner then escalates it itself, with no reason).
    assert_eq!(tries_until_asked(&h, &next, &id), 18);
    let asked = escalation(&next, &id);
    assert!(asked.get("reason_code").is_none());
    assert_eq!(
        chat_lines(&h),
        ["Tamma restarted, and this work went on from where it stopped."]
    );
    // Once the cell answered, the tries are forgotten.
    let binding = common::status(&next, &id)["outputs"]["cloud_binding"].clone();
    assert!(binding.get("cell_resume_tries").is_none());
    assert!(binding.get("resume_retries").is_none());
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
    let planner = Restarted::new([
        CloudResume::CellUnavailable,
        CloudResume::Escalated {
            reason: "history_incomplete".into(),
        },
    ]);
    let next = restarted(&h, &planner);
    // One try the cell could not answer, so there is a count to forget.
    assert_eq!(next.drive(&id).unwrap(), "waiting");
    h.clock.advance(1_000);
    assert!(next.resume_cloud_backoff(&id).unwrap());
    assert_eq!(next.drive(&id).unwrap(), "escalated");
    assert_eq!(escalation(&next, &id)["reason_code"], "history_incomplete");
    // The cell answered: a person's go-on counts afresh.
    let binding = common::status(&next, &id)["outputs"]["cloud_binding"].clone();
    assert!(binding.get("cell_resume_tries").is_none());
    assert!(binding.get("resume_retries").is_none());
    assert_eq!(
        h.events_of("WORKFLOW.RUN.ESCALATED").last().unwrap()["reason_code"],
        "history_incomplete"
    );
    assert!(chat_lines(&h).is_empty());
}

/// A run the cell had already ended when Tamma came back (engine 21 answers the resume with its
/// ending) ends with the run's own ending: nothing says it went on, the tries are forgotten,
/// and nothing starts afresh (the planner panics on a start).
#[test]
fn a_run_the_cell_had_finished_ends_as_it_ended_and_says_nothing_went_on() {
    let (h, id) = interrupted();
    let planner = Restarted::new([CloudResume::CellUnavailable, CloudResume::Finished]);
    let next = restarted(&h, &planner);
    // One try the cell could not answer, so there is a count to forget.
    assert_eq!(next.drive(&id).unwrap(), "waiting");
    let binding = common::status(&next, &id)["outputs"]["cloud_binding"].clone();
    assert_eq!(binding["cell_resume_tries"], 1);
    assert_eq!(binding["resume_retries"], 1);
    h.clock.advance(1_000);
    assert!(next.resume_cloud_backoff(&id).unwrap());
    assert_eq!(next.drive(&id).unwrap(), "escalated");
    assert_eq!(planner.resumes(), 2);
    assert!(chat_lines(&h).is_empty(), "nothing went on");
    let binding = common::status(&next, &id)["outputs"]["cloud_binding"].clone();
    assert!(binding.get("cell_resume_tries").is_none());
    assert!(binding.get("resume_retries").is_none());
}

/// Once the person was asked after the tries were spent, their go-on asks the cell again at
/// once: no wait is left from the last try. (The count is not started again: a cell that still
/// cannot answer asks them again at once, rather than for another round.)
#[test]
fn a_person_going_on_after_the_tries_were_spent_asks_the_cell_again_at_once() {
    let (h, id) = interrupted();
    let mut outcomes = cell_unavailable(12);
    outcomes.push(CloudResume::Resumed);
    let planner = Restarted::new(outcomes);
    let next = restarted(&h, &planner);
    assert_eq!(tries_until_asked(&h, &next, &id), 12);
    assert!(
        common::status(&next, &id)["outputs"]["cloud_binding"]
            .get("retry_after_ms")
            .is_none(),
        "no wait is left for the person's go-on"
    );
    next.workflow_resume(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(planner.resumes(), 13, "asked again at once");
    assert_eq!(
        chat_lines(&h),
        ["Tamma restarted, and this work went on from where it stopped."]
    );
}

/// The cell halts the bound run; a continuation's run escalates (so the work stops there).
/// `at_resume`: Tamma finds the halt at its resume, after the restart (else it sees it live).
struct Halting {
    at_resume: bool,
    resumed: Mutex<bool>,
    /// The `cloud_binding` each continuation started with.
    starts: Mutex<Vec<Value>>,
}

impl Halting {
    fn new(at_resume: bool) -> Arc<Self> {
        Arc::new(Self {
            at_resume,
            resumed: Mutex::new(false),
            starts: Mutex::new(Vec::new()),
        })
    }
}

impl CloudPlanner for Halting {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        let binding = row.outputs.get("cloud_binding").cloned().unwrap();
        self.starts.lock().unwrap().push(binding);
        Ok("continuation-run".into())
    }
    fn status(&self, run_id: &str) -> Result<String> {
        if run_id == "continuation-run" {
            return Ok("escalated".into());
        }
        assert_eq!(run_id, "server-run");
        if self.at_resume && !*self.resumed.lock().unwrap() {
            return Ok("interrupted".into());
        }
        Ok("halted".into())
    }
    fn cancel(&self, _: &str) -> Result<()> {
        panic!("cancelled the halted run")
    }
    fn resume(&self, _: &WorkflowRow, run_id: &str) -> Result<CloudResume> {
        assert!(self.at_resume, "resumed a run that was never interrupted");
        assert_eq!(run_id, "server-run");
        *self.resumed.lock().unwrap() = true;
        Ok(CloudResume::Ended {
            reason: "run_expired".into(),
        })
    }
}

/// A halt Tamma finds at its resume goes on as the same halt seen live: one line says it
/// ended, then the same continuation starts. When Tamma noticed changes nothing; the halt
/// policy itself is the same for both.
#[test]
fn a_halt_found_at_the_resume_goes_on_as_the_same_halt_seen_live() {
    let mut continued = Vec::new();
    for at_resume in [false, true] {
        let (h, id) = interrupted();
        let planner = Halting::new(at_resume);
        let next = h.open();
        next.set_cloud_planner(planner.clone());
        assert_eq!(
            next.drive(&id).unwrap(),
            "escalated",
            "at_resume {at_resume}"
        );
        let lines = chat_lines(&h);
        if at_resume {
            assert_eq!(
                lines,
                ["Tamma restarted. This work ran past its time limit while Tamma was stopped, so it ended."]
            );
        } else {
            assert!(lines.is_empty());
        }
        let starts = planner.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 1, "one continuation, at_resume {at_resume}");
        continued.push(starts);
    }
    assert_eq!(continued[0], continued[1], "the same continuation");
    assert_eq!(continued[0][0]["run_id"], "server-run");
    assert_eq!(continued[0][0]["continuations"], 1);
}

/// The run goes on after a restart, and Tamma stops again while the same drive still watches
/// it: what each status read says, in order.
struct StopsAgain {
    /// Status reads: `interrupted` until the first resume, `running` once, then `interrupted`.
    phase: Mutex<u8>,
    seen: Mutex<Vec<&'static str>>,
    resumes: Mutex<u32>,
}

impl CloudPlanner for StopsAgain {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, _: &WorkflowRow, _: &str) -> Result<String> {
        panic!(
            "started a fresh run in place of the stopped one (reads: {:?})",
            self.seen.lock().unwrap()
        )
    }
    fn status(&self, run_id: &str) -> Result<String> {
        assert_eq!(run_id, "server-run");
        let mut phase = self.phase.lock().unwrap();
        let said = match *phase {
            1 => {
                *phase = 2;
                "running"
            }
            _ => "interrupted",
        };
        self.seen.lock().unwrap().push(said);
        Ok(said.into())
    }
    fn cancel(&self, _: &str) -> Result<()> {
        panic!(
            "cancelled the stopped run (reads: {:?})",
            self.seen.lock().unwrap()
        )
    }
    fn resume(&self, _: &WorkflowRow, run_id: &str) -> Result<CloudResume> {
        assert_eq!(run_id, "server-run");
        *self.resumes.lock().unwrap() += 1;
        let mut phase = self.phase.lock().unwrap();
        Ok(match *phase {
            0 => {
                *phase = 1;
                CloudResume::Resumed
            }
            // Tamma is stopping again.
            _ => CloudResume::Stopping,
        })
    }
}

/// A run that went on after a restart, and that Tamma stops again while the same drive still
/// watches it, is a new stop: it is left for the next restart as the first one was, the work
/// stays running with the same run, and nothing is started afresh or cancelled.
#[test]
fn a_second_stop_while_the_same_drive_watches_the_run_leaves_it_for_the_restart() {
    let (h, id) = interrupted();
    let planner = Arc::new(StopsAgain {
        phase: Mutex::new(0),
        seen: Mutex::new(Vec::new()),
        resumes: Mutex::new(0),
    });
    let next = h.open();
    next.set_cloud_planner(planner.clone());
    let stopped = next.drive(&id).unwrap_err();
    let seen = planner.seen.lock().unwrap().clone();
    assert_eq!(
        stopped.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING),
        "reads: {seen:?}"
    );
    assert_eq!(seen, ["interrupted", "running", "interrupted"]);
    assert_eq!(*planner.resumes.lock().unwrap(), 2, "reads: {seen:?}");
    let saved = common::status(&h.open(), &id);
    assert_eq!(saved["status"], "running", "reads: {seen:?}");
    assert_eq!(saved["outputs"]["cloud_binding"]["run_id"], "server-run");
    assert_eq!(
        chat_lines(&h),
        ["Tamma restarted, and this work went on from where it stopped."]
    );
}
