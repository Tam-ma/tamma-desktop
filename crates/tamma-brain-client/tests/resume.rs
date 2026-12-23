//! A run Tamma's stop left `interrupted` goes on from where the cell says it is, through
//! `BrainService::resume_run` and the loopback mock Brain: a stop never cancels the run, a run
//! is driven once however many resumes ask for it, and a wait that expired while Tamma was
//! stopped ends the run as the cell ended it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::ExactCall;
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor, RegisterParams,
    ResumeOutcome, RetryPolicy, RunIdParams, RunPendingParams, RunStartParams, SetSessionParams,
    StepContext,
};

const MARKER: &str = "SENTINEL-resume-BRIEF";
const SEAT: &str = "h.e30.s";

/// Counts the calls it runs; the first `stop_first` of them say Tamma is stopping.
#[derive(Default)]
struct Counting {
    ran: AtomicUsize,
    stop_first: usize,
}

impl ExactCallExecutor for Counting {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        let n = self.ran.fetch_add(1, Ordering::SeqCst);
        if n < self.stop_first {
            return CallOutcome::failed(tamma_brain_client::STOPPING);
        }
        // Long enough for a second resume to find the first one driving.
        std::thread::sleep(Duration::from_millis(50));
        CallOutcome::default()
    }
}

fn config(dir: &std::path::Path) -> BrainConfig {
    let mut cfg = BrainConfig::new(dir.join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 3,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.event_poll = Duration::from_millis(20);
    cfg
}

async fn paid(dir: &std::path::Path, mock: &MockBrain, exec: Arc<Counting>) -> BrainService {
    let svc = BrainService::open(config(dir), exec).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    let session: SetSessionParams = serde_json::from_value(json!({"seat_jwt": SEAT})).unwrap();
    svc.set_session(session).await.unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();
    svc
}

fn start_params(workflow: &str) -> RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": workflow,
        "issue": {"title": "Fix retry loop", "summary": "", "labels": [], "language": "rust"},
        "wait": false,
    }))
    .unwrap()
}

fn status(svc: &BrainService, run_id: &str) -> Value {
    svc.run_status(RunIdParams {
        run_id: run_id.into(),
    })
    .unwrap()
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn pending(svc: &BrainService, run_id: &str) -> Vec<Value> {
    svc.run_pending(RunPendingParams {
        run_id: Some(run_id.into()),
    })
    .unwrap()["pending"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_resumes_of_one_run_start_one_driver_and_the_step_runs_once() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stopped = Arc::new(Counting {
        stop_first: 1,
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, stopped.clone()).await;
    let started = svc
        .run_start(start_params("provider_turn.v1"))
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the stop left the run", || {
        status(&svc, &run)["status"] == "interrupted"
    })
    .await;
    assert!(mock.receipts().is_empty(), "{:?}", mock.receipts());

    let exec = Arc::new(Counting::default());
    let (a, b) = tokio::join!(
        svc.resume_run(&run, exec.clone()),
        svc.resume_run(&run, exec.clone())
    );
    let mut outcomes = [a.unwrap(), b.unwrap()];
    outcomes.sort_by_key(|o| format!("{o:?}"));
    assert_eq!(
        outcomes,
        [ResumeOutcome::AlreadyDriven, ResumeOutcome::Resumed],
        "one driver"
    );
    until("the resumed run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    assert_eq!(exec.ran.load(Ordering::SeqCst), 1, "the step ran once");
    assert_eq!(mock.resumes(&run), 1, "one resume reached the cell");
    assert_eq!(mock.receipts().len(), 1, "{:?}", mock.receipts());
    // A finished run is not picked up again.
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::NotResumable
    );
    svc.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_at_a_question_leaves_the_run_interrupted_and_a_restart_asks_it_again() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    let asked = pending(&svc, &run)[0].clone();

    svc.shutdown(Duration::from_secs(5)).await;
    let left = status(&svc, &run);
    assert_eq!(left["status"], "interrupted", "a stop is no cancel: {left}");
    assert_eq!(mock.count("/v1/workflows/cancel"), 0, "nothing cancelled");
    drop(svc);

    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert!(
        pending(&svc, &run).is_empty(),
        "nothing asked before the resume"
    );
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Resumed
    );
    until("the same question", || !pending(&svc, &run).is_empty()).await;
    let again = pending(&svc, &run)[0].clone();
    for key in ["wait_id", "question", "options", "kind", "stage_id"] {
        assert_eq!(again[key], asked[key], "{key}");
    }
    assert_eq!(status(&svc, &run)["status"], "awaiting_human");
    svc.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_that_expired_while_tamma_was_stopped_ends_the_run_as_the_cell_ended_it() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    svc.shutdown(Duration::from_secs(5)).await;
    drop(svc);

    mock.expire_waits();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Resumed
    );
    until("the run ended", || status(&svc, &run)["status"] == "halted").await;
    let ended = status(&svc, &run);
    assert_eq!(ended["escalation_code"], "wait_expired", "{ended}");
    assert!(pending(&svc, &run).is_empty());
    assert_eq!(mock.resumes(&run), 0, "nothing asked the cell to resume");
    svc.shutdown(Duration::from_secs(1)).await;
}
