//! A run Tamma's stop left `interrupted` goes on from where the cell says it is, through
//! `BrainService::resume_run` and the loopback mock Brain: a stop never cancels the run, a run
//! is driven once however many resumes ask for it, and a wait that expired while Tamma was
//! stopped ends the run as the cell ended it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{
    AwaitHumanDirective, ErrorCode, ExactCall, HaltCode, HumanWaitKind, ModelTier, Role,
    StepDirective, WaitBinds, WaitOption,
};
use tamma_brain_client::{
    BrainClientError, BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor,
    NotRestored, RegisterParams, ResumeOutcome, RetryPolicy, RunIdParams, RunPendingParams,
    RunRespondParams, RunStartParams, SetSessionParams, StepContext,
};

const MARKER: &str = "SENTINEL-resume-BRIEF";
const SEAT: &str = "h.e30.s";

/// Counts the calls it runs; the first `stop_first` of them say Tamma is stopping.
#[derive(Default)]
struct Counting {
    ran: AtomicUsize,
    stop_first: usize,
    /// How often a resume told it the run goes on with it.
    resumed: AtomicUsize,
    /// What the run had reached cannot be read back.
    unreadable: bool,
    /// What the run had reached cannot be read back the first time it is asked for.
    unreadable_once: AtomicBool,
    /// Its steps wait while this is set.
    hold: AtomicBool,
}

impl ExactCallExecutor for Counting {
    fn resuming(&self, _run_id: &str) -> Result<(), NotRestored> {
        self.resumed.fetch_add(1, Ordering::SeqCst);
        if self.unreadable || self.unreadable_once.swap(false, Ordering::SeqCst) {
            return Err(NotRestored::Unreadable);
        }
        Ok(())
    }

    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        let n = self.ran.fetch_add(1, Ordering::SeqCst);
        if n < self.stop_first {
            return CallOutcome::failed(tamma_brain_client::STOPPING);
        }
        while self.hold.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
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
    paid_with(config(dir), mock, exec).await
}

async fn paid_with(cfg: BrainConfig, mock: &MockBrain, exec: Arc<Counting>) -> BrainService {
    let svc = BrainService::open(cfg, exec).unwrap();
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
    assert_eq!(left["status"], "interrupted", "a stop is no cancel");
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
        ResumeOutcome::Ended(HaltCode::WaitExpired)
    );
    until("the run ended", || status(&svc, &run)["status"] == "halted").await;
    let ended = status(&svc, &run);
    assert_eq!(ended["escalation_code"], "wait_expired");
    assert!(pending(&svc, &run).is_empty());
    assert_eq!(mock.resumes(&run), 0, "nothing asked the cell to resume");
    svc.shutdown(Duration::from_secs(1)).await;
}

fn respond(run: &str, wait: &Value, choice: &str, by: &str) -> RunRespondParams {
    serde_json::from_value(json!({
        "run_id": run, "wait_id": wait["wait_id"], "choice": choice, "answered_by": by,
    }))
    .unwrap()
}

/// Starts `await-human.v1` and stops Tamma at its question: the run is left `interrupted`.
async fn stopped_at_question(dir: &std::path::Path, mock: &MockBrain) -> String {
    let svc = paid(dir, mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    svc.shutdown(Duration::from_secs(5)).await;
    assert_eq!(status(&svc, &run)["status"], "interrupted");
    run
}

/// A hard stop (the process killed) leaves the run as it was, still live in the store; the
/// next start marks it `interrupted`, and it goes on from the step it was at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hard_stop_leaves_a_live_run_that_goes_on_after_the_restart() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stopped = Arc::new(Counting {
        stop_first: 1,
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, stopped).await;
    let started = svc
        .run_start(start_params("provider_turn.v1"))
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the step stopped", || {
        status(&svc, &run)["status"] == "interrupted"
    })
    .await;
    drop(svc);
    // What a killed process leaves: the row still says the run is running, with no code.
    let db = rusqlite::Connection::open(dir.path().join("brain/brain.sqlite")).unwrap();
    db.execute(
        "UPDATE brain_runs SET status = 'running', last_error_code = NULL WHERE run_id = ?1",
        [&run],
    )
    .unwrap();
    drop(db);

    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(
        status(&svc, &run)["status"],
        "interrupted",
        "marked at the start"
    );
    let exec = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::Resumed
    );
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    assert_eq!(exec.ran.load(Ordering::SeqCst), 1);
    assert_eq!(mock.resumes(&run), 1);
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// The stop's code goes with the stop: a run that goes on and then ends some other way
/// (here the cell escalates it after the answer) ends as the cell ended it, never as stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_ends_after_a_resume_carries_no_code_from_the_stop() {
    for (how, ended) in [("escalate", "escalated"), ("halt", "halted")] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let run = stopped_at_question(dir.path(), &mock).await;
        let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
        assert_eq!(
            status(&svc, &run)["last_error_code"],
            "BRAIN.STOPPING",
            "the stop said so"
        );
        mock.end_on_answer(how);
        assert_eq!(
            svc.resume_run(&run, Arc::new(Counting::default()))
                .await
                .unwrap(),
            ResumeOutcome::Resumed
        );
        until("the question again", || !pending(&svc, &run).is_empty()).await;
        assert!(
            status(&svc, &run)["last_error_code"].is_null(),
            "cleared when it went on"
        );
        let wait = pending(&svc, &run)[0].clone();
        svc.run_respond(respond(&run, &wait, "reject", "user"))
            .await
            .unwrap();
        until("the run ended", || status(&svc, &run)["status"] == ended).await;
        let row = status(&svc, &run);
        assert!(row["last_error_code"].is_null(), "{how}");
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

/// An approval shown again after a restart cannot be checked against the plan it was for (the
/// cell's list of open waits does not carry it): it may be declined, never approved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_shown_again_after_a_restart_can_only_be_declined() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    svc.resume_run(&run, Arc::new(Counting::default()))
        .await
        .unwrap();
    until("the question again", || !pending(&svc, &run).is_empty()).await;
    let wait = pending(&svc, &run)[0].clone();
    assert_eq!(wait["kind"], "plan_decision");
    assert_eq!(wait["approval_unchecked"], true);
    let e = svc
        .run_respond(respond(&run, &wait, "approve", "user"))
        .await
        .unwrap_err();
    assert!(matches!(e, BrainClientError::Invalid(_)), "{e:?}");
    assert_eq!(mock.count("/v1/workflows/respond"), 0, "refused here");
    svc.run_respond(respond(&run, &wait, "reject", "user"))
        .await
        .unwrap();
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A cell (or a seat) that cannot be asked at the restart leaves the run `interrupted`, to try
/// again: never "cannot go on", which would start the work afresh. A cell that failed on its
/// side says so (the engine bounds how often in a row); a refused seat is this computer's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cell_that_cannot_be_asked_at_the_restart_leaves_the_run_to_try_again() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    for (status_code, code, outcome) in [
        (503, ErrorCode::Unavailable, ResumeOutcome::CellUnavailable),
        (500, ErrorCode::Internal, ResumeOutcome::CellUnavailable),
        (429, ErrorCode::RateLimited, ResumeOutcome::CellUnavailable),
        (401, ErrorCode::Unauthorized, ResumeOutcome::Retry),
    ] {
        mock.inject("/v1/workflows/active", status_code, code);
        let tried = Arc::new(Counting::default());
        assert_eq!(
            svc.resume_run(&run, tried.clone()).await.unwrap(),
            outcome,
            "{status_code}"
        );
        assert_eq!(status(&svc, &run)["status"], "interrupted");
        // A try that does not go on finds nothing of the run's work.
        assert_eq!(tried.resumed.load(Ordering::SeqCst), 0, "{status_code}");
    }
    assert_eq!(mock.resumes(&run), 0);
    // Two tries at once: only the one that drives the run is told it goes on.
    let (a, b) = (Arc::new(Counting::default()), Arc::new(Counting::default()));
    let (ra, rb) = tokio::join!(
        svc.resume_run(&run, a.clone()),
        svc.resume_run(&run, b.clone())
    );
    let mut outcomes = [ra.unwrap(), rb.unwrap()];
    outcomes.sort_by_key(|o| format!("{o:?}"));
    assert_eq!(
        outcomes,
        [ResumeOutcome::AlreadyDriven, ResumeOutcome::Resumed],
        "the next try goes on"
    );
    assert_eq!(
        a.resumed.load(Ordering::SeqCst) + b.resumed.load(Ordering::SeqCst),
        1,
        "told once"
    );
    until("the question again", || !pending(&svc, &run).is_empty()).await;
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A person's cancel stays a cancel when Tamma stops at the same time, and reaches the cell
/// even when Tamma stopped before it could send it: the run is never picked up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_then_a_stop_leaves_the_run_cancelled_and_the_cell_gets_the_cancel() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    // The cell cannot take the cancel now.
    mock.inject("/v1/workflows/cancel", 503, ErrorCode::Unavailable);
    let v = svc
        .run_cancel(RunIdParams {
            run_id: run.clone(),
        })
        .unwrap();
    assert_eq!(v["cancelled"], true);
    svc.shutdown(Duration::from_secs(5)).await;
    assert_eq!(
        status(&svc, &run)["status"],
        "cancelled",
        "a cancel, not a stop"
    );
    drop(svc);

    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(status(&svc, &run)["status"], "cancelled");
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::NotResumable
    );
    let before = mock.count("/v1/workflows/cancel");
    svc.send_pending_cancels().await;
    assert_eq!(
        mock.count("/v1/workflows/cancel"),
        before + 1,
        "sent at the start"
    );
    svc.send_pending_cancels().await;
    assert_eq!(
        mock.count("/v1/workflows/cancel"),
        before + 1,
        "and only once"
    );
    assert_eq!(mock.resumes(&run), 0);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A cancel of a run Tamma's stop left (nothing drives it yet) ends it on the cell too, and it
/// is never picked up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_of_a_run_the_stop_left_ends_it_on_the_cell() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let v = svc
        .run_cancel(RunIdParams {
            run_id: run.clone(),
        })
        .unwrap();
    assert_eq!(v["cancelled"], true, "a stopped run can be cancelled");
    until("the cell got the cancel", || {
        mock.count("/v1/workflows/cancel") == 1
    })
    .await;
    assert_eq!(status(&svc, &run)["status"], "cancelled");
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::NotResumable
    );
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A cancel while the resumed run waits again ends it here and on the cell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_after_a_resume_ends_the_run_on_the_cell() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    svc.resume_run(&run, Arc::new(Counting::default()))
        .await
        .unwrap();
    until("the question again", || !pending(&svc, &run).is_empty()).await;
    svc.run_cancel(RunIdParams {
        run_id: run.clone(),
    })
    .unwrap();
    until("cancelled", || status(&svc, &run)["status"] == "cancelled").await;
    until("the cell got the cancel", || {
        mock.count("/v1/workflows/cancel") == 1
    })
    .await;
    svc.shutdown(Duration::from_secs(1)).await;
}

/// Tamma stopping while it would resume a run leaves the run for the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_while_tamma_stops_leaves_the_run_for_the_restart() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    svc.shutdown(Duration::from_secs(1)).await;
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Stopping
    );
    assert_eq!(status(&svc, &run)["status"], "interrupted");
    assert_eq!(mock.count("/v1/workflows/active"), 0);
}

/// A run that ran past its time while Tamma was stopped ends here as the cell ended it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_ran_past_its_time_while_tamma_was_stopped_ends_as_the_cell_ended_it() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    mock.expire_run(&run);
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Ended(HaltCode::RunExpired)
    );
    until("the run ended", || status(&svc, &run)["status"] == "halted").await;
    assert_eq!(status(&svc, &run)["escalation_code"], "run_expired");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// The cell's list of open waits leaves out `expires_at_ms` for a wait with no deadline: shown
/// again, it still has none, so only a person may answer it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_with_no_deadline_shown_again_after_a_restart_still_needs_a_person() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.waits_without_deadline();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    // No deadline is never a deadline in the past: the run goes on, it is not ended.
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Resumed
    );
    until("the question again", || !pending(&svc, &run).is_empty()).await;
    let wait = pending(&svc, &run)[0].clone();
    assert_eq!(wait["expires_at_ms"], 0);
    assert_ne!(status(&svc, &run)["status"], "halted");
    assert_eq!(wait["requires_user_answer"], true);
    let e = svc
        .run_respond(respond(&run, &wait, "reject", "auto"))
        .await
        .unwrap_err();
    assert!(matches!(e, BrainClientError::Invalid(_)), "{e:?}");
    svc.run_respond(respond(&run, &wait, "reject", "user"))
        .await
        .unwrap();
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    svc.shutdown(Duration::from_secs(1)).await;
}

// ── Lite (tamma-brain #113): no `/workflows/active`, `respond {run_token, resume_state}` ─────

/// The `respond` bodies that asked the cell to resume.
fn resume_bodies(mock: &MockBrain) -> Vec<Value> {
    mock.requests()
        .into_iter()
        .filter(|(path, b)| path == "/v1/workflows/respond" && !b["resume_state"].is_null())
        .map(|(_, b)| b)
        .collect()
}

/// On Lite a restart at a question asks the cell where the run is (there is no list to read),
/// and gets the same wait back with the token it sent: the person answers it as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_lite_a_restart_at_a_question_shows_the_same_wait_with_the_same_token() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.lite();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    let asked = pending(&svc, &run)[0].clone();
    svc.shutdown(Duration::from_secs(5)).await;
    drop(svc);

    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Resumed
    );
    until("the same question", || !pending(&svc, &run).is_empty()).await;
    assert_eq!(pending(&svc, &run)[0], asked, "shown again exactly");
    let sent = resume_bodies(&mock);
    assert_eq!(sent.len(), 1, "one resume");
    assert!(sent[0].get("wait_id").is_none() && sent[0].get("choice").is_none());
    assert_eq!(mock.resumes(&run), 0, "a wait shown again records nothing");
    svc.run_respond(respond(&run, &asked, "reject", "user"))
        .await
        .unwrap();
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A wait shown again on Lite is the cell's own wait, as it sent it: its binding, its deadline
/// and the options it marked for the Orchestrator are kept exactly, never filled in here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_lite_a_wait_shown_again_keeps_its_binds_deadline_and_marks() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.lite();
    let deadline = 4_102_444_800_000; // 2100-01-01
    let plan = StepDirective {
        step_id: "step-plan-1".into(),
        step_seq: 1,
        stage_id: "plan".into(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role: Role::Planner,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: "Plan it.".into(),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(2),
            skill: None,
            timeout_ms: None,
        }],
        max_retries: 0,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-lite".into(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        reads_stages: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    };
    let option = |id: &str, orchestrator: bool| WaitOption {
        id: id.into(),
        label: id.into(),
        orchestrator,
    };
    let ask = AwaitHumanDirective {
        wait_id: "wait-lite".into(),
        step_seq: 2,
        stage_id: "approve_plan".into(),
        kind: HumanWaitKind::PlanDecision,
        reason_code: None,
        question: "Go ahead with the plan?".into(),
        options: vec![
            option("approve", false),
            option("decline", true),
            option("later", true),
        ],
        action_key: None,
        assumed: None,
        assumption_reason: None,
        expires_at_ms: deadline,
        questions: Vec::new(),
        binds: Some(WaitBinds::Structured {
            name: "plan".into(),
            sha256: "0".repeat(64),
        }),
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: None,
    };
    mock.set_playbook_directives("lite-ask", vec![plan]);
    mock.set_playbook_waits("lite-ask", vec![("plan", ask)]);
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("lite-ask")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    let asked = pending(&svc, &run)[0].clone();
    svc.shutdown(Duration::from_secs(5)).await;
    drop(svc);

    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Resumed
    );
    until("the question again", || !pending(&svc, &run).is_empty()).await;
    let again = pending(&svc, &run)[0].clone();
    assert_eq!(again, asked, "shown again exactly");
    assert_eq!(again["binds"], "plan");
    assert_eq!(again["expires_at_ms"], deadline);
    let marks: Vec<(String, bool)> = again["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (
                o["id"].as_str().unwrap().to_owned(),
                o["orchestrator"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        marks,
        [
            ("approve".to_owned(), false),
            ("decline".to_owned(), true),
            ("later".to_owned(), true)
        ]
    );
    assert!(again.get("approval_unchecked").is_none());
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A Lite token dies 48 hours after its wait opened. A resume that finds it expired ends the
/// try for good: it is not tried again, and the run is left for a fresh one to continue.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_lite_an_expired_token_ends_the_resume_without_a_retry() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.lite();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    mock.advance_lite_clock(48 * 60 * 60 * 1000);
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::NotResumable
    );
    assert_eq!(resume_bodies(&mock).len(), 1, "asked once, not again");
    assert!(pending(&svc, &run).is_empty());
    assert_eq!(status(&svc, &run)["status"], "interrupted");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// On Lite a run stopped at its step gets the step again (a higher step sequence) and runs it
/// once, however many resumes ask.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_lite_a_run_stopped_at_its_step_runs_it_once_after_the_restart() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.lite();
    let dir = tempfile::tempdir().unwrap();
    let stopped = Arc::new(Counting {
        stop_first: 1,
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, stopped).await;
    let started = svc
        .run_start(start_params("provider_turn.v1"))
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the stop left the run", || {
        status(&svc, &run)["status"] == "interrupted"
    })
    .await;

    let exec = Arc::new(Counting::default());
    let (a, b) = tokio::join!(
        svc.resume_run(&run, exec.clone()),
        svc.resume_run(&run, exec.clone())
    );
    let mut outcomes = [a.unwrap(), b.unwrap()];
    outcomes.sort_by_key(|o| format!("{o:?}"));
    assert_eq!(
        outcomes,
        [ResumeOutcome::AlreadyDriven, ResumeOutcome::Resumed]
    );
    until("the resumed run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    assert_eq!(exec.ran.load(Ordering::SeqCst), 1, "the step ran once");
    assert_eq!(mock.resumes(&run), 1, "one resume reached the cell");
    svc.shutdown(Duration::from_secs(1)).await;
}

// ── tamma-brain #115: `/workflows/active` leaves out a run the gateway cannot read ──────────

/// A run left out of the cell's list is no ended run: it is asked where it is, and goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_left_out_of_the_open_list_goes_on_from_its_step() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stopped = Arc::new(Counting {
        stop_first: 1,
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, stopped).await;
    let started = svc
        .run_start(start_params("provider_turn.v1"))
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the stop left the run", || {
        status(&svc, &run)["status"] == "interrupted"
    })
    .await;
    mock.unlist(&run);

    let exec = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::Resumed
    );
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    assert_eq!(exec.ran.load(Ordering::SeqCst), 1, "the step ran once");
    assert_eq!(mock.resumes(&run), 1, "asked the run itself");
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A run at a question left out of the list cannot be shown again from it (a full cell refuses
/// a resume at a wait): it keeps its local state, `interrupted`, never ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_at_a_question_left_out_of_the_open_list_is_not_ended() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    mock.unlist(&run);
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::NotResumable
    );
    assert_eq!(resume_bodies(&mock).len(), 1, "asked the run itself");
    let left = status(&svc, &run);
    assert_eq!(left["status"], "interrupted");
    assert!(left["escalation_code"].is_null());
    assert_eq!(mock.count("/v1/workflows/cancel"), 0);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A run whose kept `for_each` lists cannot be read fails at its resume with its code, before
/// anything reports it as going on: the cell is not asked for it and no step runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_lists_cannot_be_read_fails_at_its_resume_and_never_goes_on() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stopped = Arc::new(Counting {
        stop_first: 1,
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, stopped).await;
    let started = svc
        .run_start(start_params("provider_turn.v1"))
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the stop left the run", || {
        status(&svc, &run)["status"] == "interrupted"
    })
    .await;
    svc.store()
        .set_for_each_history(&run, &"not a map")
        .unwrap();
    let asked = mock.requests().len();

    let exec = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::NotResumable
    );
    let row = status(&svc, &run);
    assert_eq!(row["status"], "failed");
    assert_eq!(row["last_error_code"], "BRAIN.LOCAL_STATE");
    assert_eq!(exec.ran.load(Ordering::SeqCst), 0, "no step ran");
    assert_eq!(mock.requests().len(), asked, "the cell was not asked");
    assert_eq!(mock.resumes(&run), 0);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A person's cancel stays a cancel: a cancelled run whose lists cannot be read is not
/// resumed, and is not marked failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_run_with_unreadable_lists_stays_cancelled() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let v = svc
        .run_cancel(RunIdParams {
            run_id: run.clone(),
        })
        .unwrap();
    assert_eq!(v["cancelled"], true);
    svc.store()
        .set_for_each_history(&run, &"not a map")
        .unwrap();
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::NotResumable
    );
    let row = status(&svc, &run);
    assert_eq!(row["status"], "cancelled");
    assert_ne!(row["last_error_code"], "BRAIN.LOCAL_STATE");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A run the cell refused to go on with, whose history the cell lost (engine 20
/// `history_incomplete`, no ending in what is left): nothing says how it ended, so it is
/// neither done again by a fresh run nor ended; the person is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_history_the_cell_lost_is_not_redone_but_escalated() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    mock.expire_run_losing_history(&run);
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let exec = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::Escalated(tamma_brain_client::service::HISTORY_INCOMPLETE)
    );
    let row = status(&svc, &run);
    assert_eq!(row["status"], "escalated");
    assert_eq!(
        row["escalation_code"],
        tamma_brain_client::service::HISTORY_INCOMPLETE,
    );
    // The stop's code is gone: an escalated run that kept it would read as failed.
    assert!(row["last_error_code"].is_null());
    // What the cell lost is said to whoever reads the run's events.
    let events = svc
        .run_events(tamma_brain_client::RunEventsParams {
            run_id: run.clone(),
            after_seq: None,
        })
        .await
        .unwrap();
    assert_eq!(events["history_incomplete"], true);
    assert_eq!(exec.resumed.load(Ordering::SeqCst), 0, "it does not go on");
    assert_eq!(exec.ran.load(Ordering::SeqCst), 0);
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// The events of a run the cell refused cannot be read (the gateway's `502
/// CELL.UPSTREAM_ERROR` for a cell's `events_unreadable`): that is no "not ended", which
/// would start the work afresh. The run waits to be asked again, and then ends as the cell
/// ended it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreadable_events_at_the_restart_leave_the_run_to_try_again_never_afresh() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    mock.expire_run(&run);
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    mock.inject("/v1/workflows/events", 502, ErrorCode::CellUpstreamError);
    let tried = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, tried.clone()).await.unwrap(),
        ResumeOutcome::CellUnavailable
    );
    assert_eq!(status(&svc, &run)["status"], "interrupted");
    assert_eq!(tried.resumed.load(Ordering::SeqCst), 0);
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    let ended = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, ended.clone()).await.unwrap(),
        ResumeOutcome::Ended(HaltCode::RunExpired),
        "asked again, it ends as the cell ended it"
    );
    // A run the cell ended does not go on: nothing of its work is looked for or made again.
    assert_eq!(ended.resumed.load(Ordering::SeqCst), 0);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// The cell refuses the events of a run it said finished (a Full cell's `401
/// run_token_expired`): that is its answer, and asking again gives the same one. Nothing says
/// how it ended, and a run the cell finished is never started afresh: the person is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_events_at_the_restart_are_the_cells_answer() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    mock.expire_run(&run);
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    mock.inject("/v1/workflows/events", 401, ErrorCode::RunTokenExpired);
    let read_before = mock.count("/v1/workflows/events");
    let tried = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, tried.clone()).await.unwrap(),
        ResumeOutcome::Escalated(tamma_brain_client::service::ENDED_ON_CELL)
    );
    assert_eq!(
        mock.count("/v1/workflows/events") - read_before,
        1,
        "asked once"
    );
    assert_eq!(status(&svc, &run)["status"], "escalated");
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    assert_eq!(tried.resumed.load(Ordering::SeqCst), 0);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// What the run had reached on this computer cannot be read back: it never goes on without
/// it. The run is left to be tried again, and goes on once it can be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_reached_state_cannot_be_read_waits_and_never_goes_on_bare() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let run = stopped_at_question(dir.path(), &mock).await;
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let unreadable = Arc::new(Counting {
        unreadable: true,
        ..Default::default()
    });
    assert_eq!(
        svc.resume_run(&run, unreadable.clone()).await.unwrap(),
        ResumeOutcome::Retry
    );
    assert_eq!(unreadable.resumed.load(Ordering::SeqCst), 1);
    let row = status(&svc, &run);
    assert_eq!(row["status"], "interrupted");
    assert_eq!(row["active"], false, "the run is let go");
    assert!(pending(&svc, &run).is_empty(), "nothing is asked");
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Resumed
    );
    until("the question again", || !pending(&svc, &run).is_empty()).await;
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A run another try drives while Tamma stops is left to the restart: the try says Tamma is
/// stopping, never that the run is driven (which the engine would take as going on).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_while_tamma_stops_says_stopping_even_for_a_driven_run() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stopped = Arc::new(Counting {
        stop_first: 1,
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, stopped).await;
    let started = svc
        .run_start(start_params("provider_turn.v1"))
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the stop left the run", || {
        status(&svc, &run)["status"] == "interrupted"
    })
    .await;
    let driving = Arc::new(Counting {
        hold: AtomicBool::new(true),
        ..Default::default()
    });
    assert_eq!(
        svc.resume_run(&run, driving.clone()).await.unwrap(),
        ResumeOutcome::Resumed
    );
    until("its step runs", || driving.ran.load(Ordering::SeqCst) > 0).await;
    svc.shutdown(Duration::from_millis(10)).await;
    assert_eq!(status(&svc, &run)["active"], true, "still driven");
    assert_eq!(
        svc.resume_run(&run, Arc::new(Counting::default()))
            .await
            .unwrap(),
        ResumeOutcome::Stopping
    );
    driving.hold.store(false, Ordering::SeqCst);
}

/// A run waiting on a question whose history the cell lost (engine 20 `history_incomplete`,
/// no ending in what is left) is asked whether it still waits, on Full from the open list and
/// on Lite from the wait it gives again: it does, so the question stays open and the person
/// answers it as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_run_whose_history_the_cell_lost_still_waits_when_the_run_says_so() {
    for lite in [false, true] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        if lite {
            mock.lite();
        }
        let dir = tempfile::tempdir().unwrap();
        let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
        let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
        let run = started["run_id"].as_str().unwrap().to_owned();
        until("the question", || !pending(&svc, &run).is_empty()).await;
        let asked = pending(&svc, &run)[0].clone();
        let asks = || {
            if lite {
                resume_bodies(&mock).len()
            } else {
                mock.count("/v1/workflows/active")
            }
        };
        let before = asks();
        mock.lose_history(&run);
        until("the run was asked", || asks() > before).await;
        // It said it still waits: while no new event arrives it is not asked again, however
        // many polls pass (one each 20 ms here).
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(asks(), before + 1, "lite {lite}: asked once");
        let row = status(&svc, &run);
        assert_eq!(row["status"], "awaiting_human", "lite {lite}");
        assert_eq!(
            pending(&svc, &run),
            std::slice::from_ref(&asked),
            "lite {lite}"
        );
        svc.run_respond(respond(&run, &asked, "reject", "user"))
            .await
            .unwrap();
        until("the run finished", || {
            status(&svc, &run)["status"] == "completed"
        })
        .await;
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

/// A run waiting on a question whose history the cell lost, and that the cell no longer
/// shows waiting: nothing tells whether the wait closed or how the run ended. It is neither
/// left waiting on a guess nor ended: the person is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_run_the_cell_lost_and_cannot_say_is_escalated() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    mock.expire_run_losing_history(&run);
    until("the person is asked", || {
        status(&svc, &run)["status"] == "escalated"
    })
    .await;
    let row = status(&svc, &run);
    assert_eq!(
        row["escalation_code"],
        tamma_brain_client::service::HISTORY_INCOMPLETE,
    );
    assert!(pending(&svc, &run).is_empty(), "the question is closed");
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    svc.shutdown(Duration::from_secs(1)).await;
}

// ── tamma #874 (engine 21): a resume of a finished run answers with how it ended ────────────

/// A run stopped at its step, with Tamma's own counting executor.
async fn stopped_at_step(dir: &std::path::Path, mock: &MockBrain) -> (BrainService, String) {
    let stopped = Arc::new(Counting {
        stop_first: 1,
        ..Default::default()
    });
    let svc = paid(dir, mock, stopped).await;
    let started = svc
        .run_start(start_params("provider_turn.v1"))
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the stop left the run", || {
        status(&svc, &run)["status"] == "interrupted"
    })
    .await;
    (svc, run)
}

/// A run that completed on the cell while Tamma was stopped ends here as completed, whether
/// or not the cell says it ended it itself: nothing goes on, nothing is made again, and no
/// fresh run starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_the_cell_finished_while_tamma_was_stopped_ends_here_as_it_ended() {
    for by_cell in [false, true] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        mock.answer_resumes_with_endings(by_cell);
        let dir = tempfile::tempdir().unwrap();
        let (svc, run) = stopped_at_step(dir.path(), &mock).await;
        mock.complete_run(&run);

        let exec = Arc::new(Counting::default());
        assert_eq!(
            svc.resume_run(&run, exec.clone()).await.unwrap(),
            ResumeOutcome::Finished,
            "ended_by_cell {by_cell}"
        );
        until("the run completed", || {
            status(&svc, &run)["status"] == "completed"
        })
        .await;
        let st = status(&svc, &run);
        assert!(st["last_error_code"].is_null(), "no failure of Tamma's");
        assert_eq!(exec.resumed.load(Ordering::SeqCst), 0, "nothing comes back");
        assert_eq!(exec.ran.load(Ordering::SeqCst), 0, "no step runs");
        assert_eq!(mock.resumes(&run), 0, "the cell changed nothing");
        assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

/// A run the cell halted while Tamma was stopped, answered with its halt, ends here halted
/// with the cell's code: never as a failure of Tamma's, and with or without `ended_by_cell`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_the_cell_halted_while_tamma_was_stopped_ends_with_the_cells_code() {
    for by_cell in [false, true] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        mock.answer_resumes_with_endings(by_cell);
        let dir = tempfile::tempdir().unwrap();
        let (svc, run) = stopped_at_step(dir.path(), &mock).await;
        mock.expire_run(&run);
        let events_before = mock.count("/v1/workflows/events");

        let exec = Arc::new(Counting::default());
        assert_eq!(
            svc.resume_run(&run, exec.clone()).await.unwrap(),
            ResumeOutcome::Ended(HaltCode::RunExpired),
            "ended_by_cell {by_cell}"
        );
        until("the run halted", || {
            status(&svc, &run)["status"] == "halted"
        })
        .await;
        let st = status(&svc, &run);
        assert_eq!(st["escalation_code"], "run_expired");
        assert!(st["last_error_code"].is_null(), "no failure of Tamma's");
        assert_eq!(exec.resumed.load(Ordering::SeqCst), 0, "nothing comes back");
        assert_eq!(exec.ran.load(Ordering::SeqCst), 0, "no step runs");
        assert_eq!(
            mock.count("/v1/workflows/events"),
            events_before,
            "the resume's own answer says how it ended"
        );
        assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

// ── Fable round 3: a resume that cannot succeed by trying again asks the person ─────────────

/// The cell refuses a run's resume at its step with an answer asking again would only repeat
/// (a `400`, a run token it does not know, a `403`, a `422`, an answer that cannot be read):
/// the person is asked, never left to try for ever, and nothing runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_the_cell_refuses_for_good_asks_the_person() {
    for (code, error) in [
        (400, ErrorCode::BadRequest),
        (401, ErrorCode::InvalidRunToken),
        (403, ErrorCode::Forbidden),
        (422, ErrorCode::InvalidInputs),
        (200, ErrorCode::BadRequest),
    ] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (svc, run) = stopped_at_step(dir.path(), &mock).await;
        mock.inject("/v1/workflows/respond", code, error);
        let exec = Arc::new(Counting::default());
        assert_eq!(
            svc.resume_run(&run, exec.clone()).await.unwrap(),
            ResumeOutcome::Escalated(tamma_brain_client::service::RESUME_REFUSED),
            "{code}"
        );
        let row = status(&svc, &run);
        assert_eq!(row["status"], "escalated", "{code}");
        assert_eq!(row["escalation_code"], "resume_refused", "{code}");
        assert!(row["last_error_code"].is_null(), "{code}");
        assert_eq!(exec.resumed.load(Ordering::SeqCst), 0, "{code}");
        assert_eq!(exec.ran.load(Ordering::SeqCst), 0, "{code}");
        assert_eq!(mock.count("/v1/workflows/start"), 1, "{code}: no fresh run");
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

/// The cell's open list refused for good (a `400`, a `403`) is its answer too: the person is
/// asked. Only the seat's own sign-in refused (`401 unauthorized`) waits, uncounted, for this
/// computer to put it right (see the table in
/// `a_cell_that_cannot_be_asked_at_the_restart_leaves_the_run_to_try_again`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_list_the_cell_refuses_for_good_asks_the_person() {
    for (code, error) in [(400, ErrorCode::BadRequest), (403, ErrorCode::Forbidden)] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let run = stopped_at_question(dir.path(), &mock).await;
        let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
        mock.inject("/v1/workflows/active", code, error);
        let exec = Arc::new(Counting::default());
        assert_eq!(
            svc.resume_run(&run, exec.clone()).await.unwrap(),
            ResumeOutcome::Escalated(tamma_brain_client::service::RESUME_REFUSED),
            "{code}"
        );
        assert_eq!(status(&svc, &run)["status"], "escalated", "{code}");
        assert_eq!(exec.resumed.load(Ordering::SeqCst), 0, "{code}");
        assert!(
            pending(&svc, &run).is_empty(),
            "{code}: nothing is asked again"
        );
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

/// The cell moves a run resumed at its step to a new token. A try that stops after that (what
/// the run had reached cannot be read yet) keeps the new token: the next try asks with it,
/// and the run goes on, instead of being refused for the token the cell moved on from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_try_that_stops_after_the_cell_answered_keeps_the_new_token() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (svc, run) = stopped_at_step(dir.path(), &mock).await;
    let once = Arc::new(Counting::default());
    once.unreadable_once.store(true, Ordering::SeqCst);
    assert_eq!(
        svc.resume_run(&run, once.clone()).await.unwrap(),
        ResumeOutcome::Retry
    );
    assert_eq!(mock.resumes(&run), 1, "the cell answered, with a new token");
    assert_eq!(status(&svc, &run)["status"], "interrupted");
    // With the token the cell moved on from, this try would be refused (`401
    // invalid_run_token`) and the person asked.
    let exec = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::Resumed
    );
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    assert_eq!(exec.ran.load(Ordering::SeqCst), 1, "the step ran once");
    assert_eq!(mock.resumes(&run), 2);
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// Tamma stops while the cell's answer to a resume is on its way: the cell moved the run to a
/// new token, and the try ends `Stopping`. That token is kept all the same, so the restart
/// asks with it and the run goes on, instead of being refused for the token the cell moved on
/// from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_the_cell_answers_a_resume_keeps_the_new_token_for_the_restart() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (svc, run) = stopped_at_step(dir.path(), &mock).await;
    mock.github_delay("/v1/workflows/respond", 400);
    let exec = Arc::new(Counting::default());
    let (tried, ()) = tokio::join!(svc.resume_run(&run, exec.clone()), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        svc.shutdown(Duration::from_secs(1)).await;
    });
    assert_eq!(tried.unwrap(), ResumeOutcome::Stopping);
    assert_eq!(mock.resumes(&run), 1, "the cell answered, with a new token");
    assert_eq!(
        exec.ran.load(Ordering::SeqCst),
        0,
        "nothing ran while stopping"
    );
    drop(svc);

    // The restart: the same home, opened again (its settings, sign-in and device kept).
    let exec = Arc::new(Counting::default());
    let svc = BrainService::open(config(dir.path()), exec.clone()).unwrap();
    assert_eq!(status(&svc, &run)["status"], "interrupted");
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::Resumed
    );
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    assert_eq!(exec.ran.load(Ordering::SeqCst), 1, "the step ran once");
    assert_eq!(mock.resumes(&run), 2);
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// The cell moves a resumed run to a new token that this computer cannot keep (its store
/// refuses the write): the old token is spent on the cell, so the run neither goes on nor
/// waits to be tried with it again. The person is asked, saying why; nothing runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_token_that_cannot_be_kept_asks_the_person() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (svc, run) = stopped_at_step(dir.path(), &mock).await;
    let db = rusqlite::Connection::open(dir.path().join("brain").join("brain.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER keep_no_token BEFORE UPDATE OF run_token ON brain_runs \
         WHEN NEW.run_token IS NOT OLD.run_token \
         BEGIN SELECT RAISE(ABORT, 'no new token'); END;",
    )
    .unwrap();
    drop(db);
    let exec = Arc::new(Counting::default());
    assert_eq!(
        svc.resume_run(&run, exec.clone()).await.unwrap(),
        ResumeOutcome::Escalated(tamma_brain_client::service::RUN_TOKEN_NOT_KEPT)
    );
    assert_eq!(mock.resumes(&run), 1, "the cell answered, with a new token");
    let left = status(&svc, &run);
    assert_eq!(left["status"], "escalated");
    assert_eq!(left["escalation_code"], "run_token_not_kept");
    assert_eq!(exec.ran.load(Ordering::SeqCst), 0, "nothing ran");
    assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A run waiting on a question that the cell's list leaves out, whose history the cell lost:
/// a run left out of the list is no ending (as at a resume). The run itself is asked; a Full
/// cell refuses to resume a run that waits on a person, so it still waits, and the question
/// stays open and nothing is cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_run_the_list_leaves_out_still_waits_when_its_history_is_lost() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    let asked = pending(&svc, &run)[0].clone();
    let before = resume_bodies(&mock).len();
    mock.unlist(&run);
    mock.lose_history(&run);
    until("the run was asked", || resume_bodies(&mock).len() > before).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(status(&svc, &run)["status"], "awaiting_human");
    assert_eq!(pending(&svc, &run), std::slice::from_ref(&asked));
    assert_eq!(
        mock.count("/v1/workflows/cancel"),
        0,
        "nothing is cancelled"
    );
    svc.run_respond(respond(&run, &asked, "reject", "user"))
        .await
        .unwrap();
    until("the run finished", || {
        status(&svc, &run)["status"] == "completed"
    })
    .await;
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A waiting run whose history the cell lost, and whose open list the cell refuses for good
/// (a `403`): that is the list's answer, not the run's. The run itself is asked; a Full cell
/// refuses to resume a run that waits on a person, so it still waits, the question stays open
/// and nothing is cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_run_whose_list_the_cell_refuses_is_asked_itself_and_still_waits() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    let asked = pending(&svc, &run)[0].clone();
    let before = resume_bodies(&mock).len();
    mock.inject("/v1/workflows/active", 403, ErrorCode::Forbidden);
    mock.lose_history(&run);
    until("the run was asked", || resume_bodies(&mock).len() > before).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(status(&svc, &run)["status"], "awaiting_human");
    assert_eq!(pending(&svc, &run), std::slice::from_ref(&asked));
    assert_eq!(
        mock.count("/v1/workflows/cancel"),
        0,
        "nothing is cancelled"
    );
    svc.shutdown(Duration::from_secs(1)).await;
}

/// How the cell takes the cancel of a run escalated mid-wait.
#[derive(Clone, Copy, Debug)]
enum CancelAnswer {
    Taken,
    Refused,
    Unanswered,
}

/// A waiting run whose history the cell lost, that the list leaves out and whose own resume the
/// cell refuses for good (a `403`): that is the run's own answer, and it does not show the wait
/// open. The person is asked, and the cell's run, which nothing here drives any more, is
/// cancelled once, whether the cell takes the cancel, refuses it or does not answer it (the
/// escalation never waits for it, and it is not sent again).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_run_whose_own_resume_the_cell_refuses_is_escalated_and_cancelled_once() {
    for answer in [
        CancelAnswer::Taken,
        CancelAnswer::Refused,
        CancelAnswer::Unanswered,
    ] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
        let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
        let run = started["run_id"].as_str().unwrap().to_owned();
        until("the question", || !pending(&svc, &run).is_empty()).await;
        match answer {
            CancelAnswer::Taken => {}
            CancelAnswer::Refused => mock.inject("/v1/workflows/cancel", 403, ErrorCode::Forbidden),
            // Far past the cancel's wait (one event poll here).
            CancelAnswer::Unanswered => mock.github_delay("/v1/workflows/cancel", 3_000),
        }
        mock.inject("/v1/workflows/respond", 403, ErrorCode::Forbidden);
        mock.unlist(&run);
        mock.lose_history(&run);
        until("the person is asked", || {
            status(&svc, &run)["status"] == "escalated"
        })
        .await;
        if matches!(answer, CancelAnswer::Unanswered) {
            assert_eq!(
                mock.count("/v1/workflows/cancel"),
                0,
                "the escalation did not wait for the cancel"
            );
        }
        assert_eq!(
            status(&svc, &run)["escalation_code"],
            tamma_brain_client::service::HISTORY_INCOMPLETE,
            "{answer:?}"
        );
        assert!(
            pending(&svc, &run).is_empty(),
            "{answer:?}: the question is closed"
        );
        until("the cell's run is cancelled", || {
            mock.count("/v1/workflows/cancel") == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            mock.count("/v1/workflows/cancel"),
            1,
            "{answer:?}: sent once"
        );
        assert_eq!(
            mock.count("/v1/workflows/start"),
            1,
            "{answer:?}: no fresh run"
        );
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

/// Tamma stops while the cancel of a run escalated mid-wait is still on its way: the stop
/// does not wait for the cell's answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_does_not_wait_for_the_cancel_of_an_escalated_run() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    // The cancel would wait one poll for the cell.
    cfg.event_poll = Duration::from_secs(3);
    let svc = paid_with(cfg, &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    mock.github_delay("/v1/workflows/cancel", 60_000);
    mock.inject("/v1/workflows/respond", 403, ErrorCode::Forbidden);
    mock.unlist(&run);
    mock.lose_history(&run);
    let before = mock.count("/v1/workflows/respond");
    until("the run was asked", || {
        mock.count("/v1/workflows/respond") > before
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stopping = Instant::now();
    svc.shutdown(Duration::from_secs(10)).await;
    assert!(
        stopping.elapsed() < Duration::from_millis(1_500),
        "the stop waited {:?}",
        stopping.elapsed()
    );
}

/// A waiting run whose history the cell lost, while the cell cannot answer whether it still
/// waits (each list read fails with a `503`): it is asked again, but not at every poll. The
/// asks are spaced out, doubling, and the run still waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asks_the_cell_cannot_answer_are_spaced_out() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    for _ in 0..64 {
        mock.inject("/v1/workflows/active", 503, ErrorCode::Unavailable);
    }
    let before = mock.count("/v1/workflows/active");
    mock.lose_history(&run);
    // 50 polls of 20 ms: an ask at every poll would be about 50.
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    let asks = mock.count("/v1/workflows/active") - before;
    assert!((2..=8).contains(&asks), "asked {asks} times");
    assert_eq!(status(&svc, &run)["status"], "awaiting_human");
    assert_eq!(mock.count("/v1/workflows/cancel"), 0);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// A waiting run whose history the cell lost, while the cell's answer to whether it still
/// waits cannot be read: that is not the cell's answer, so the run still waits and nothing is
/// cancelled; the next ask, read, finds the wait open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_that_cannot_be_read_leaves_the_run_waiting() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Counting::default())).await;
    let started = svc.run_start(start_params("await-human.v1")).await.unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    until("the question", || !pending(&svc, &run).is_empty()).await;
    let asked = pending(&svc, &run)[0].clone();
    mock.inject("/v1/workflows/active", 200, ErrorCode::Internal);
    let before = mock.count("/v1/workflows/active");
    mock.lose_history(&run);
    until("asked twice", || {
        mock.count("/v1/workflows/active") >= before + 2
    })
    .await;
    assert_eq!(status(&svc, &run)["status"], "awaiting_human");
    assert_eq!(pending(&svc, &run), std::slice::from_ref(&asked));
    assert_eq!(mock.count("/v1/workflows/cancel"), 0);
    svc.shutdown(Duration::from_secs(1)).await;
}

/// An older cell refuses the resume of a run it finished (`409 instance_finished`) while it
/// still lists the run at its step (Full), or with no list at all (Lite): either way the run
/// is never started afresh, and with no ending in its events the person is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_answer_at_the_step_or_on_lite_is_never_started_afresh() {
    for lite in [false, true] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (svc, run) = stopped_at_step(dir.path(), &mock).await;
        if lite {
            mock.lite();
        }
        mock.inject("/v1/workflows/respond", 409, ErrorCode::InstanceFinished);
        let exec = Arc::new(Counting::default());
        assert_eq!(
            svc.resume_run(&run, exec.clone()).await.unwrap(),
            ResumeOutcome::Escalated(tamma_brain_client::service::ENDED_ON_CELL),
            "lite {lite}"
        );
        assert_eq!(status(&svc, &run)["status"], "escalated", "lite {lite}");
        assert_eq!(exec.ran.load(Ordering::SeqCst), 0, "lite {lite}");
        assert_eq!(
            mock.count("/v1/workflows/start"),
            1,
            "lite {lite}: no fresh run"
        );
        svc.shutdown(Duration::from_secs(1)).await;
    }
}

/// An older cell (before engine 21) refuses the resume of a run it finished
/// (`409 instance_finished`). Any `run.finished` in its events is an ending: one this computer
/// can end the run with (a policy stop) ends it here; one it cannot (`completed`, without the
/// run's receipt) asks the person. Neither starts the work afresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_an_older_cell_finished_is_never_started_afresh() {
    for halted in [false, true] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (svc, run) = stopped_at_step(dir.path(), &mock).await;
        mock.complete_run(&run);
        if halted {
            mock.push_event(
                &run,
                json!({"kind": "run.finished", "outcome": "policy_violation"}),
            );
        }
        let exec = Arc::new(Counting::default());
        let outcome = svc.resume_run(&run, exec.clone()).await.unwrap();
        if halted {
            assert_eq!(outcome, ResumeOutcome::Ended(HaltCode::PolicyViolation));
            until("the run halted", || {
                status(&svc, &run)["status"] == "halted"
            })
            .await;
            assert_eq!(status(&svc, &run)["escalation_code"], "policy_violation");
        } else {
            assert_eq!(
                outcome,
                ResumeOutcome::Escalated(tamma_brain_client::service::ENDED_ON_CELL)
            );
            assert_eq!(status(&svc, &run)["status"], "escalated");
        }
        assert!(
            status(&svc, &run)["last_error_code"].is_null(),
            "halted {halted}"
        );
        assert_eq!(exec.resumed.load(Ordering::SeqCst), 0, "halted {halted}");
        assert_eq!(exec.ran.load(Ordering::SeqCst), 0, "halted {halted}");
        assert_eq!(
            mock.count("/v1/workflows/start"),
            1,
            "halted {halted}: no fresh run"
        );
        svc.shutdown(Duration::from_secs(1)).await;
    }
}
