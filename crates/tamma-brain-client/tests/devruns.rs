//! `desktop-debug` and `desktop-coding` on the wire, against the loopback mock with a scripted
//! policy: what a start carries, receipts outside the cells' closed sets never leave this
//! computer, the `needs_debug` retry carries only a root-cause hash, and an issue cycle's
//! `desktop-coding` child is driven by the executor (where the trusted values are measured).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::devruns::{
    CodingCheck, CodingReceipt, DebugQuestion, DebugReceipt, DESKTOP_CODING_WORKFLOW_ID,
    DESKTOP_DEBUG_WORKFLOW_ID,
};
use tamma_brain_client::mock::{DevPolicy, MockBrain};
use tamma_brain_client::protocol::{
    ActiveRunsRequest, ChildOutcome, Decision, ExactCall, NextStepRequest, RunContext, RunOrigin,
    StepReceipt, SubWorkflowSpawn,
};
use tamma_brain_client::{
    BrainClientError, BrainConfig, BrainResult, BrainService, CallOutcome, ChildRun,
    ConfigureParams, ExactCallExecutor, RegisterParams, RetryPolicy, RunStartParams,
    SetSessionParams, StepContext,
};
use tokio_util::sync::CancellationToken;

const MARKER: &str = "SENTINEL-devruns-wire";
const SEAT: &str = "h.e30.s";
const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A two-step stand-in for the cells' policies. The state is the stage the run is at.
#[derive(Debug, Default)]
struct Policy;

fn execute(stage: &str, seq: u32) -> Value {
    json!({"kind": "execute", "stage_id": stage, "step_seq": seq, "brief": format!("Run {stage}.")})
}

fn doc(kind: &str) -> Value {
    json!({"kind": kind, "sha256": HEX, "byte_len": 10})
}

fn needs_debug() -> Value {
    json!({"kind": "await_human", "body": {"wait_id": "w-1", "step_seq": 2, "stage_id": "green",
        "kind": "escalation", "reason_code": "needs_debug", "question": "Green failed 3 times.",
        "options": [{"id": "retry", "label": "Retry"}, {"id": "abort", "label": "Abort"}],
        "expires_at_ms": 4_102_444_800_000u64}})
}

impl DevPolicy for Policy {
    fn start(&self, workflow_id: &str, labels: &[String], _: u64) -> (String, Value) {
        let child = labels.iter().any(|l| l == "tamma:revision");
        match workflow_id {
            DESKTOP_DEBUG_WORKFLOW_ID => ("intake".into(), execute("intake", 1)),
            _ if child => ("design-child".into(), execute("design", 1)),
            _ => ("design".into(), execute("design", 1)),
        }
    }

    fn next_step(
        &self,
        _: &str,
        state: &str,
        _: u32,
        stage_id: &str,
        _: &Value,
        _: u64,
    ) -> Option<(String, Value)> {
        match (state, stage_id) {
            ("intake", "intake") => Some((
                "done".into(),
                json!({"kind": "complete", "body": {"stage_id": "complete", "assumed": false,
                    "document": doc("other"), "fix": doc("patch"), "regression_test": doc("test_report")}}),
            )),
            ("design", "design") => Some(("wait".into(), needs_debug())),
            ("design-child", "design") => Some((
                "done".into(),
                json!({"kind": "complete", "body": {"stage_id": "complete", "assumed": false,
                    "coding": {"tests_written": 2, "red_tests_failed": 2}}}),
            )),
            _ => None,
        }
    }

    fn respond(
        &self,
        _: &str,
        state: &str,
        _: &str,
        choice: &str,
        answer: Option<&str>,
        _: u64,
    ) -> (String, Value) {
        match (state, choice, answer) {
            ("wait", "retry", Some(_)) => ("green".into(), execute("green", 3)),
            ("wait", "abort", _) => (
                "done".into(),
                json!({"kind": "escalate", "body": {"stage_id": "green", "reason_code": "needs_person", "message": "Stopped."}}),
            ),
            _ => (state.into(), needs_debug()),
        }
    }

    fn active(&self, _: &str, state: &str) -> Value {
        json!({"stage_id": state, "round": 0})
    }
}

/// Runs the parent's own steps; drives a `desktop-coding` child to its end like Desktop does.
#[derive(Default)]
struct Exec {
    service: OnceLock<Arc<BrainService>>,
    children: Mutex<Vec<String>>,
}

impl ExactCallExecutor for Exec {
    fn execute(&self, _: &StepContext<'_>, _: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }

    fn takes_child(&self, workflow_id: &str) -> bool {
        workflow_id == DESKTOP_CODING_WORKFLOW_ID
    }

    fn run_child(
        &self,
        _parent: &str,
        child: SubWorkflowSpawn,
        _cancel: &CancellationToken,
    ) -> BrainResult<ChildRun> {
        self.children
            .lock()
            .unwrap()
            .push(child.child_run_id.clone());
        let svc = self.service.get().unwrap().clone();
        let req = NextStepRequest {
            run_token: child.child_run_token.clone(),
            step_seq: child.directive.step_seq,
            stage_id: child.directive.stage_id.clone(),
            receipt: coding_receipt(),
        };
        let r = tokio::runtime::Handle::current().block_on(svc.devrun_next_step(&req))?;
        let Decision::Complete(_) = r.decision else {
            return Err(BrainClientError::Protocol(
                "the child did not complete".into(),
            ));
        };
        Ok(ChildRun {
            outcome: ChildOutcome::Completed,
            completion_proof: r.run_token,
            cancelled: false,
        })
    }
}

fn coding_receipt() -> StepReceipt {
    let mut r = receipt();
    r.coding = Some(CodingReceipt {
        checks: Some(vec![CodingCheck {
            id: "conventions".into(),
            status: "done".into(),
            evidence: format!("sha256:{HEX}"),
        }]),
        ..CodingReceipt::default()
    });
    r
}

fn receipt() -> StepReceipt {
    serde_json::from_value(json!({"status": "succeeded"})).unwrap()
}

fn context() -> RunContext {
    RunContext {
        device_id: "dev-1".into(),
        thread_id: "t-abc".into(),
        project_id: Some("p-abc".into()),
        request_id: Some("r-abc".into()),
        origin: RunOrigin::Issue,
    }
}

async fn paid(dir: &std::path::Path, mock: &MockBrain, exec: Arc<Exec>) -> Arc<BrainService> {
    let mut cfg = BrainConfig::new(dir.join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(10),
    };
    cfg.event_poll = Duration::from_millis(20);
    let svc = Arc::new(BrainService::open(cfg, exec.clone()).unwrap());
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(serde_json::from_value::<SetSessionParams>(json!({"seat_jwt": SEAT})).unwrap())
        .await
        .unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();
    let _ = exec.service.set(svc.clone());
    svc
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_debug_run_starts_with_a_fixed_title_and_sends_only_closed_values() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_dev_policy(Arc::new(Policy));
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Exec::default())).await;
    assert!(svc.devruns_available());

    let labels = vec![
        "tamma:backend-bug".to_owned(),
        "customer:acme".to_owned(),
        "tamma:cause-unknown".to_owned(),
    ];
    let started = svc
        .devrun_start(DESKTOP_DEBUG_WORKFLOW_ID, context(), &labels, "req-1")
        .await
        .unwrap();
    assert!(started.directive.compiled_brief.contains(MARKER));
    let (_, body) = mock
        .requests()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/start")
        .unwrap();
    assert_eq!(body["workflow_id"], DESKTOP_DEBUG_WORKFLOW_ID);
    assert_eq!(body["issue"]["title"], "Desktop bug report");
    assert!(body["issue"]["summary"].as_str().is_none_or(str::is_empty));
    assert_eq!(body["issue"]["labels"], json!(["tamma:backend-bug"]));
    assert_eq!(body["run_context"]["thread_id"], "t-abc");
    // The same request id returns the same run.
    let again = svc
        .devrun_start(DESKTOP_DEBUG_WORKFLOW_ID, context(), &labels, "req-1")
        .await
        .unwrap();
    assert_eq!(again.run_id, started.run_id);

    // A question with its own text, not this computer's opaque id, never leaves.
    let mut open = receipt();
    open.debug = Some(DebugReceipt {
        verdict: Some("clarify".into()),
        questions: Some(vec![DebugQuestion {
            id: None,
            text: "Which export format crashes for dev@example.invalid?".into(),
            options: vec![],
        }]),
        ..DebugReceipt::default()
    });
    let sent_before = mock.count("/v1/workflows/next-step");
    let err = svc
        .devrun_next_step(&NextStepRequest {
            run_token: started.run_token.clone(),
            step_seq: 1,
            stage_id: "intake".into(),
            receipt: open,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, BrainClientError::Invalid(_)), "{err:?}");
    assert_eq!(mock.count("/v1/workflows/next-step"), sent_before);

    let mut closed = receipt();
    closed.debug = Some(DebugReceipt {
        verdict: Some("ready".into()),
        environment: Some("target_runtime".into()),
        ..DebugReceipt::default()
    });
    let done = svc
        .devrun_next_step(&NextStepRequest {
            run_token: started.run_token,
            step_seq: 1,
            stage_id: "intake".into(),
            receipt: closed,
        })
        .await
        .unwrap();
    let Decision::Complete(summary) = done.decision else {
        panic!("not complete");
    };
    assert_eq!(summary.fix.unwrap().sha256, HEX);
    assert_eq!(summary.regression_test.unwrap().sha256, HEX);
    assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("completed"));
    for body in mock.request_bodies() {
        let s = body.to_string();
        assert!(!s.contains(MARKER), "the brief went back to the server");
        assert!(!s.contains("example.invalid"));
        assert!(!s.contains("customer:acme"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_needs_debug_retry_answers_with_a_root_cause_hash_only() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_dev_policy(Arc::new(Policy));
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Exec::default())).await;
    let started = svc
        .devrun_start(
            DESKTOP_CODING_WORKFLOW_ID,
            context(),
            &["tamma:feature".into()],
            "req-2",
        )
        .await
        .unwrap();
    let waiting = svc
        .devrun_next_step(&NextStepRequest {
            run_token: started.run_token,
            step_seq: 1,
            stage_id: "design".into(),
            receipt: coding_receipt(),
        })
        .await
        .unwrap();
    let Decision::AwaitHuman(wait) = &waiting.decision else {
        panic!("not waiting");
    };
    assert_eq!(wait.reason_code.as_deref(), Some("needs_debug"));
    // The server lists the open run with its wait.
    let active = svc
        .devrun_active(&ActiveRunsRequest::default())
        .await
        .unwrap();
    assert_eq!(active.runs.len(), 1);

    // The root cause's text never goes: only its hash reference does.
    let sent_before = mock.count("/v1/workflows/respond");
    for bad in [
        "ROOT CAUSE: the CSV writer drops the header",
        "root cause document sha256:abc",
    ] {
        let err = svc
            .devrun_respond(
                &waiting.run_token,
                &wait.wait_id,
                "retry",
                Some(bad),
                tamma_brain_client::protocol::AnsweredBy::Auto,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BrainClientError::Invalid(_)), "{err:?}");
    }
    assert_eq!(mock.count("/v1/workflows/respond"), sent_before);
    let answer = format!("root cause document sha256:{HEX}");
    let next = svc
        .devrun_respond(
            &waiting.run_token,
            &wait.wait_id,
            "retry",
            Some(&answer),
            tamma_brain_client::protocol::AnsweredBy::Auto,
        )
        .await
        .unwrap();
    let Decision::Execute(step) = next.decision else {
        panic!("green did not run again");
    };
    assert_eq!(step.stage_id, "green");
    let (_, body) = mock
        .requests()
        .into_iter()
        .rfind(|(p, _)| p == "/v1/workflows/respond")
        .unwrap();
    assert_eq!(body["choice"], "retry");
    assert_eq!(body["answer"], answer.as_str());
    assert_eq!(body["answered_by"], "auto");
    // The seat cancels the run.
    svc.devrun_cancel(&next.run_token).await.unwrap();
    assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("halted"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_issue_cycles_coding_child_is_driven_by_the_executor() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_dev_policy(Arc::new(Policy));
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(Exec::default());
    let svc = paid(dir.path(), &mock, exec.clone()).await;
    let params: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "coding-child.v1",
        "issue": {"title": "Greet the admin", "labels": ["tamma:revision"]},
        "wait": true,
    }))
    .unwrap();
    let v = svc.run_start(params).await.unwrap();
    assert_eq!(v["status"], "completed", "{v}");
    let runs = mock.dev_runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let (child_id, workflow, parent, outcome) = &runs[0];
    assert_eq!(workflow, DESKTOP_CODING_WORKFLOW_ID);
    assert!(parent.is_some());
    assert_eq!(outcome.as_deref(), Some("completed"));
    // The executor drove it, and its final token was the parent's completion proof.
    assert_eq!(
        *exec.children.lock().unwrap(),
        std::slice::from_ref(child_id)
    );
    assert!(mock.fan_in_verified());
}

/// How a [`CancelExec`] ends the `desktop-coding` child it is handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndChild {
    /// Desktop's cleanup cancels the child, then cancels it again (with the new token, and
    /// with the token whose answer was "lost").
    Cancel,
    /// The child completes, then a cancel arrives for it.
    FinishThenCancel,
    /// The parent is cancelled; then the child's own cancel arrives.
    CancelParent,
    /// A gateway that cannot cancel a child yet.
    OldGateway,
}

struct CancelExec {
    service: OnceLock<Arc<BrainService>>,
    mock: Arc<MockBrain>,
    end: EndChild,
    seen: Mutex<Vec<String>>,
}

fn kind_of(d: &Decision) -> &'static str {
    match d {
        Decision::Execute(_) => "execute",
        Decision::AwaitHuman(_) => "await_human",
        Decision::Complete(_) => "complete",
        Decision::NotDelivered(_) => "not_delivered",
        Decision::Escalate(_) => "escalate",
        Decision::Halt(_) => "halt",
        Decision::SpawnSubWorkflows(_) => "spawn",
    }
}

impl ExactCallExecutor for CancelExec {
    fn execute(&self, _: &StepContext<'_>, _: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }

    fn takes_child(&self, workflow_id: &str) -> bool {
        workflow_id == DESKTOP_CODING_WORKFLOW_ID
    }

    fn run_child(
        &self,
        parent: &str,
        child: SubWorkflowSpawn,
        _cancel: &CancellationToken,
    ) -> BrainResult<ChildRun> {
        let svc = self.service.get().unwrap().clone();
        let rt = tokio::runtime::Handle::current();
        let cancel = |t: &str| rt.block_on(svc.devrun_cancel(t));
        let step = |t: &str| {
            rt.block_on(svc.devrun_next_step(&NextStepRequest {
                run_token: t.to_owned(),
                step_seq: child.directive.step_seq,
                stage_id: child.directive.stage_id.clone(),
                receipt: coding_receipt(),
            }))
        };
        let mut seen = self.seen.lock().unwrap();
        let token = child.child_run_token.clone();
        let halted = |proof: String| ChildRun {
            outcome: ChildOutcome::Halted,
            completion_proof: proof,
            cancelled: true,
        };
        match self.end {
            EndChild::Cancel => {
                let first = cancel(&token)?;
                seen.push(format!("first:{}", kind_of(&first.decision)));
                let again = cancel(&first.run_token)?;
                seen.push(format!("again:{}", kind_of(&again.decision)));
                let lost = cancel(&token)?;
                seen.push(format!("lost:{}", kind_of(&lost.decision)));
                let e = step(&again.run_token).unwrap_err();
                seen.push(format!("step:{:?}", e.code()));
                Ok(halted(again.run_token))
            }
            EndChild::FinishThenCancel => {
                let done = step(&token)?;
                seen.push(format!("done:{}", kind_of(&done.decision)));
                let after = cancel(&done.run_token)?;
                seen.push(format!("cancel:{}", kind_of(&after.decision)));
                Ok(ChildRun {
                    outcome: ChildOutcome::Completed,
                    completion_proof: after.run_token,
                    cancelled: false,
                })
            }
            EndChild::CancelParent => {
                let parent_token = self.mock.cycle_token(parent).unwrap();
                let p = cancel(&parent_token)?;
                seen.push(format!("parent:{}", kind_of(&p.decision)));
                // A repeat with the token held before the cancel (its answer was lost).
                let again = cancel(&parent_token)?;
                seen.push(format!("parent_again:{}", kind_of(&again.decision)));
                let state = self.mock.dev_runs()[0].3.clone().unwrap_or_default();
                seen.push(format!("child_state:{state}"));
                let c = cancel(&token)?;
                seen.push(format!("child:{}", kind_of(&c.decision)));
                Ok(halted(c.run_token))
            }
            EndChild::OldGateway => {
                self.mock.inject(
                    "/v1/workflows/cancel",
                    409,
                    tamma_brain_client::protocol::ErrorCode::NotARoot,
                );
                let e = cancel(&token).unwrap_err();
                seen.push(format!("refused:{:?}", e.code()));
                Ok(halted(token))
            }
        }
    }
}

/// Runs `coding-child.v1` with a child that `end` ends; returns the run's status and what the
/// child saw.
async fn cycle_with(end: EndChild) -> (Value, Vec<String>, Arc<MockBrain>) {
    let mock = Arc::new(MockBrain::start(SEAT, MARKER).await.unwrap());
    mock.set_dev_policy(Arc::new(Policy));
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(CancelExec {
        service: OnceLock::new(),
        mock: mock.clone(),
        end,
        seen: Mutex::new(Vec::new()),
    });
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(10),
    };
    let svc = Arc::new(BrainService::open(cfg, exec.clone()).unwrap());
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(serde_json::from_value::<SetSessionParams>(json!({"seat_jwt": SEAT})).unwrap())
        .await
        .unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();
    let _ = exec.service.set(svc.clone());
    let params: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "coding-child.v1",
        "issue": {"title": "Greet the admin", "labels": ["tamma:revision"]},
        "wait": true,
    }))
    .unwrap();
    let v = svc
        .run_start(params)
        .await
        .unwrap_or_else(|e| json!({"error": e.to_string()}));
    let seen = exec.seen.lock().unwrap().clone();
    (v, seen, mock)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_seat_cancels_a_coding_child_and_a_repeat_cancel_answers_halt_again() {
    let (v, seen, mock) = cycle_with(EndChild::Cancel).await;
    assert_eq!(
        seen,
        [
            "first:halt",
            "again:halt",
            "lost:halt",
            "step:Some(InstanceFinished)"
        ]
    );
    assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("halted"));
    // The parent's fan-in sees the child did not complete.
    assert_eq!(v["status"], "escalated", "{v}");
    assert!(!mock.fan_in_verified());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_of_a_child_that_already_finished_answers_how_it_ended() {
    let (v, seen, mock) = cycle_with(EndChild::FinishThenCancel).await;
    assert_eq!(seen, ["done:complete", "cancel:complete"]);
    assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("completed"));
    // The token the cancel answered with is still the child's completion proof.
    assert_eq!(v["status"], "completed", "{v}");
    assert!(mock.fan_in_verified());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parent_cancel_ends_its_coding_child_too() {
    let (v, seen, mock) = cycle_with(EndChild::CancelParent).await;
    assert_eq!(
        seen,
        [
            "parent:halt",
            "parent_again:halt",
            "child_state:halted",
            "child:halt"
        ]
    );
    assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("halted"));
    assert_ne!(v["status"], "completed", "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_that_cannot_cancel_a_child_yet_answers_not_a_root() {
    let (_, seen, mock) = cycle_with(EndChild::OldGateway).await;
    assert_eq!(seen, ["refused:Some(NotARoot)"]);
    // The child is left to expire there.
    assert_eq!(mock.dev_runs()[0].3, None);
}

#[tokio::test]
async fn active_runs_preserve_request_identity_and_filter_each_workflow_by_thread() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_dev_policy(Arc::new(Policy));
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Exec::default())).await;
    svc.set_session(serde_json::from_value(json!({"seat_jwt":SEAT,"seat_tier":"pro"})).unwrap())
        .await
        .unwrap();
    svc.configure(ConfigureParams {
        engine: Some(tamma_brain_client::Engine::Full),
        ..Default::default()
    })
    .unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();
    let mut expected = Vec::new();
    for id in ["first", "second"] {
        let mut ctx = context();
        ctx.thread_id = id.to_owned();
        let req = svc.requirements_start(ctx.clone(), id).await.unwrap();
        let retry = svc.requirements_start(ctx.clone(), id).await.unwrap();
        assert!(retry.run_id == req.run_id);
        let dev = svc
            .devrun_start(DESKTOP_DEBUG_WORKFLOW_ID, ctx, &[], id)
            .await
            .unwrap();
        expected.push((req.run_id, dev.run_id));
    }
    for (thread, indices) in [
        (None, vec![0usize, 1]),
        (Some("first"), vec![0]),
        (Some("other"), vec![]),
    ] {
        let filter = ActiveRunsRequest {
            thread_id: thread.map(str::to_owned),
            device_id: None,
            project_id: Some("p-abc".into()),
        };
        let runs = svc.devrun_active(&filter).await.unwrap().runs;
        let mut ids = runs.into_iter().map(|r| r.run_id).collect::<Vec<_>>();
        let mut wanted = indices
            .into_iter()
            .flat_map(|i| [expected[i].0.clone(), expected[i].1.clone()])
            .collect::<Vec<_>>();
        ids.sort();
        wanted.sort();
        assert_eq!(ids, wanted);
    }
}

/// A requirements run asked about by its token, against the mock cell: open (read until a
/// read brings nothing new), finished, and each answer the cell gives in place of its events.
/// `unknown_instance` is not an ending, a generic `not_found` and a transport failure are no
/// answer about the run at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_requirements_run_asked_by_its_token_says_how_it_stands_on_the_cell() {
    use tamma_brain_client::protocol::ErrorCode;
    use tamma_brain_client::requirements::RunOnCell;
    const EVENTS: &str = "/v1/workflows/events";

    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, Arc::new(Exec::default())).await;
    svc.set_session(serde_json::from_value(json!({"seat_jwt":SEAT,"seat_tier":"pro"})).unwrap())
        .await
        .unwrap();
    svc.configure(ConfigureParams {
        engine: Some(tamma_brain_client::Engine::Full),
        ..Default::default()
    })
    .unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();
    let run = svc.requirements_start(context(), "asked").await.unwrap();

    let reads = mock.count(EVENTS);
    assert_eq!(
        svc.requirements_ended(&run.run_token).await.unwrap(),
        RunOnCell::Open
    );
    assert_eq!(
        mock.count(EVENTS),
        reads + 2,
        "its events, then a read with nothing new"
    );

    for (status, code, says) in [
        (404, ErrorCode::UnknownInstance, RunOnCell::Unknown),
        (403, ErrorCode::Forbidden, RunOnCell::WrongAccount),
        (409, ErrorCode::CellPoolMismatch, RunOnCell::WrongAccount),
    ] {
        mock.inject(EVENTS, status, code);
        assert_eq!(
            svc.requirements_ended(&run.run_token).await.unwrap(),
            says,
            "{code:?}"
        );
    }
    // A token the cell does not accept (its key changed): `invalid_run_token`, on any retry.
    assert_eq!(
        svc.requirements_ended("rtok.not-issued.1").await.unwrap(),
        RunOnCell::Rejected
    );
    mock.inject(EVENTS, 404, ErrorCode::NotFound);
    let not_found = svc.requirements_ended(&run.run_token).await.unwrap_err();
    assert_eq!(not_found.code(), Some(ErrorCode::NotFound));

    let ended = svc.requirements_cancel(&run.run_token).await.unwrap();
    assert_eq!(
        svc.requirements_ended(&ended.run_token).await.unwrap(),
        RunOnCell::Finished
    );

    mock.stop();
    let offline = svc.requirements_ended(&ended.run_token).await.unwrap_err();
    assert!(offline.is_transient(), "{}", offline.stable_code());
}
