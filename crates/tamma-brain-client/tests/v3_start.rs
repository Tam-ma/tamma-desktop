//! Protocol v3 starts against the loopback Brain (D14-1): with the rollout gate on, a
//! full-Brain start asks for v3 with `full_v3`, the run is recorded under the workflow Brain
//! resolved (never `auto`), and a preflight `await_human` pauses the run at once, with no step
//! run before the answer. With the gate off the start stays on v2. A hygiene count over the
//! bound leaves this computer as a plain `failed`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tamma_brain_client::mock::{MockBrain, V3_AUTO_RESOLVED, V3_STEP_LIMITS_WORKFLOW};
use tamma_brain_client::protocol::{
    ExactCall, NextStepRequest, ReceiptStatus, RunContext, RunOrigin, StepReceipt,
    MAX_HYGIENE_COUNT,
};
use tamma_brain_client::Route;
use tamma_brain_client::{
    BrainConfig, BrainService, BrainStore, CallOutcome, ConfigureParams, DeviceIdentity, Engine,
    ExactCallExecutor, RegisterParams, RemoteWorkflowBrain, RetryPolicy, RunIdParams,
    RunPendingParams, RunRespondParams, RunStartParams, SetSessionParams, StepContext,
};

const MARKER: &str = "SENTINEL-V3-START";

#[derive(Default)]
struct Counting {
    calls: Mutex<Vec<String>>,
    /// How many whole steps the driver refused (`step_refused`).
    refused: Mutex<u32>,
}

impl ExactCallExecutor for Counting {
    fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        self.calls.lock().unwrap().push(call.kind().to_owned());
        CallOutcome::default()
    }

    fn step_refused(&self) {
        *self.refused.lock().unwrap() += 1;
    }
}

fn bearer() -> String {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    ["h.", claims.as_str(), ".s"].concat()
}

fn context() -> RunContext {
    RunContext {
        device_id: "dev-1".into(),
        thread_id: "t-0123".into(),
        project_id: Some("p-1".into()),
        request_id: None,
        origin: RunOrigin::Chat,
    }
}

fn start(workflow: &str) -> RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": workflow,
        "issue": {"title": "Fix retry loop"},
        "wait": false,
    }))
    .unwrap()
}

struct Seat {
    svc: BrainService,
    mock: MockBrain,
    _dir: tempfile::TempDir,
}

async fn seat(full_v3: bool) -> Seat {
    let fixture = bearer();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.event_poll = Duration::from_millis(20);
    cfg.full_v3 = full_v3;
    let svc = BrainService::open(cfg, Arc::new(Counting::default())).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: Some(Engine::Full),
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    let session: SetSessionParams = serde_json::from_value(json!({"seat_jwt": fixture})).unwrap();
    svc.set_session(session).await.unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();
    Seat {
        svc,
        mock,
        _dir: dir,
    }
}

async fn first_wait(svc: &BrainService, run_id: &str) -> serde_json::Value {
    for _ in 0..500 {
        let v = svc
            .run_pending(RunPendingParams {
                run_id: Some(run_id.to_owned()),
            })
            .unwrap();
        if v["count"] == 1 {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run never paused on a question");
}

async fn finished(svc: &BrainService, run_id: &str) -> serde_json::Value {
    for _ in 0..800 {
        let v = svc
            .run_status(RunIdParams {
                run_id: run_id.to_owned(),
            })
            .unwrap();
        if v["active"] == false && v["status"] != "running" && v["status"] != "awaiting_human" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run never finished");
}

fn start_body(mock: &MockBrain) -> serde_json::Value {
    mock.requests()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/start")
        .expect("a start")
        .1
}

#[tokio::test]
async fn a_v3_preflight_wait_pauses_at_once_and_keeps_the_resolved_workflow() {
    let s = seat(true).await;
    let exec = Arc::new(Counting::default());
    let v = s
        .svc
        .run_in_context(start("auto"), context(), exec.clone())
        .await
        .unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_owned();

    // The start negotiated v3 with the master flag.
    let body = start_body(&s.mock);
    assert_eq!(body["protocol_version"], "v3", "{body}");
    assert!(body["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c == "full_v3"));
    // v3 does not imply an optional `max_turns`: the gateway reads it from the declared
    // capabilities, so a v3 start sends it in the body and, like every start, in the header.
    assert!(body["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c == "optional_max_turns"));
    let (_, headers) = s
        .mock
        .request_headers()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/start")
        .expect("a start");
    let header = |name: &str| headers.get(name).map(String::as_str);
    assert_eq!(header("x-tamma-protocol-version"), Some("v3"));
    assert_eq!(
        header("x-tamma-client-capabilities"),
        Some("optional_max_turns")
    );

    // Paused on the preflight question with no step run and no dummy next-step.
    let pending = first_wait(&s.svc, &run_id).await;
    assert_eq!(pending["status"], "awaiting_human");
    assert_eq!(pending["pending"][0]["wait_id"], "wait-1");
    assert!(exec.calls.lock().unwrap().is_empty());
    assert_eq!(s.mock.count("/v1/workflows/next-step"), 0);

    // Recorded and answered under the workflow Brain resolved, never `auto`.
    let record = s.svc.store().run(&run_id).unwrap().expect("a run row");
    assert_eq!(record.workflow_id, V3_AUTO_RESOLVED);
    assert_eq!(v["workflow_id"], V3_AUTO_RESOLVED, "{v}");

    // The answer releases the first real step; the run then completes.
    let answer: RunRespondParams = serde_json::from_value(json!({
        "run_id": run_id, "wait_id": "wait-1", "choice": "approve",
    }))
    .unwrap();
    s.svc.run_respond(answer).await.unwrap();
    let done = finished(&s.svc, &run_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(!exec.calls.lock().unwrap().is_empty());
}

/// A v3 start answered with the unresolved `workflow_id` `auto` is refused by the driver's
/// start check: no run is recorded and no step runs, though the answer carries a first step.
#[tokio::test]
async fn a_v3_start_answered_with_an_unresolved_workflow_is_refused_before_it_is_recorded() {
    let s = seat(true).await;
    s.mock.send_unresolved_v3_starts();
    let exec = Arc::new(Counting::default());
    let refused = s
        .svc
        .run_in_context(start("feature.v1"), context(), exec.clone())
        .await
        .err();
    assert!(refused.is_some(), "an unresolved workflow must be refused");
    assert_eq!(start_body(&s.mock)["protocol_version"], "v3");
    assert!(s.svc.store().runs(10, None).unwrap().is_empty());
    assert!(exec.calls.lock().unwrap().is_empty());
    assert_eq!(s.mock.count("/v1/workflows/next-step"), 0);
}

#[tokio::test]
async fn with_the_gate_off_a_full_brain_start_stays_on_v2() {
    let s = seat(false).await;
    let v = s
        .svc
        .run_in_context(
            start("feature.v1"),
            context(),
            Arc::new(Counting::default()),
        )
        .await
        .unwrap();
    let body = start_body(&s.mock);
    assert_eq!(body["protocol_version"], "v2", "{body}");
    assert!(!body["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c == "full_v3"));
    assert!(body.get("client_facts").is_none());
    let run_id = v["run_id"].as_str().unwrap();
    let record = s.svc.store().run(run_id).unwrap().expect("a run row");
    assert_eq!(record.workflow_id, "feature.v1");
}

#[tokio::test]
async fn free_text_on_a_wait_that_keeps_answers_local_never_reaches_brain() {
    const TYPED: &str = "LOCAL-ONLY-NOTE-7f3a";
    let s = seat(true).await;
    let v = s
        .svc
        .run_in_context(start("auto"), context(), Arc::new(Counting::default()))
        .await
        .unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_owned();
    first_wait(&s.svc, &run_id).await;

    // The preflight wait says `answer_stays_local`; the person still types a note.
    let answer: RunRespondParams = serde_json::from_value(json!({
        "run_id": run_id, "wait_id": "wait-1", "choice": "approve", "answer": TYPED,
    }))
    .unwrap();
    s.svc.run_respond(answer).await.unwrap();
    let done = finished(&s.svc, &run_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    let responds: Vec<_> = s
        .mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p == "/v1/workflows/respond")
        .map(|(_, b)| b)
        .collect();
    assert_eq!(responds.len(), 1);
    assert_eq!(responds[0]["choice"], "approve");
    assert!(
        responds[0].get("answer").is_none(),
        "the answer left the device"
    );
    assert!(
        !s.mock
            .request_bodies()
            .iter()
            .any(|b| b.to_string().contains(TYPED)),
        "the typed note reached Brain"
    );
}

#[tokio::test]
async fn a_named_workflow_v3_start_runs_its_first_directive_under_that_workflow() {
    let s = seat(true).await;
    let exec = Arc::new(Counting::default());
    let v = s
        .svc
        .run_in_context(start("feature.v1"), context(), exec.clone())
        .await
        .unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_owned();
    let body = start_body(&s.mock);
    assert_eq!(body["protocol_version"], "v3", "{body}");
    let record = s.svc.store().run(&run_id).unwrap().expect("a run row");
    assert_eq!(record.workflow_id, "feature.v1");
    let done = finished(&s.svc, &run_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(!exec.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_hygiene_count_over_the_bound_reaches_brain_as_a_plain_failure() {
    let fixture = bearer();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    store.accept_workflow_consent().unwrap();
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        mock.url(),
        Arc::new(DeviceIdentity::ephemeral().unwrap()),
        Some(zeroize::Zeroizing::new(fixture)),
        store,
    );
    client.register_device(None, None).await.unwrap();
    let mut receipt = StepReceipt::status_only(ReceiptStatus::Succeeded);
    receipt.notes = Some("clean".into());
    receipt.v3.outcome = Some("clean".into());
    receipt.v3.rules_added = Some(MAX_HYGIENE_COUNT + 1);
    let req = NextStepRequest {
        run_token: "rt-unknown".into(),
        step_seq: 2,
        stage_id: "apply".into(),
        receipt,
    };
    // The mock refuses the unknown token; what matters is the body that left.
    let _ = client.next_step(&req).await;
    let sent = mock
        .requests()
        .into_iter()
        .rev()
        .find(|(p, _)| p == "/v1/workflows/next-step")
        .expect("a next-step")
        .1;
    assert_eq!(sent["receipt"], json!({"status": "failed"}), "{sent}");
    assert_eq!(sent["stage_id"], "apply");
    assert_eq!(sent["step_seq"], 2);
}

#[tokio::test]
async fn a_receipt_dial_over_100_is_refused_before_it_leaves() {
    let fixture = bearer();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    store.accept_workflow_consent().unwrap();
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        mock.url(),
        Arc::new(DeviceIdentity::ephemeral().unwrap()),
        Some(zeroize::Zeroizing::new(fixture)),
        store,
    );
    client.register_device(None, None).await.unwrap();
    let mut receipt = StepReceipt::status_only(ReceiptStatus::Succeeded);
    receipt.v3.autonomy_dial = Some(101);
    let req = NextStepRequest {
        run_token: "rt-unknown".into(),
        step_seq: 2,
        stage_id: "apply".into(),
        receipt,
    };
    let err = client.next_step(&req).await.unwrap_err();
    assert!(
        matches!(err, tamma_brain_client::BrainClientError::Invalid(_)),
        "{err:?}"
    );
    assert_eq!(mock.count("/v1/workflows/next-step"), 0);
}

#[tokio::test]
async fn an_evaluate_receipt_with_a_dial_over_100_never_leaves() {
    let fixture = bearer();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    store.accept_workflow_consent().unwrap();
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        mock.url(),
        Arc::new(DeviceIdentity::ephemeral().unwrap()),
        Some(zeroize::Zeroizing::new(fixture)),
        store,
    );
    client.register_device(None, None).await.unwrap();
    let req = |dial: u8| -> tamma_brain_client::protocol::EvaluateRequest {
        serde_json::from_value(json!({
            "run_token": "test", "kind": "gate", "autonomy": "guided",
            "receipt": {"status": "succeeded", "autonomy_dial": dial},
        }))
        .unwrap()
    };
    let err = client.evaluate(&req(101)).await.unwrap_err();
    assert!(
        matches!(err, tamma_brain_client::BrainClientError::Invalid(_)),
        "{err:?}"
    );
    assert_eq!(mock.count("/v1/workflows/evaluate"), 0);
    client.evaluate(&req(100)).await.unwrap();
    assert_eq!(mock.count("/v1/workflows/evaluate"), 1);
}

#[tokio::test]
async fn an_evaluate_receipt_with_a_hygiene_count_over_the_bound_is_sent_as_a_plain_failure() {
    let fixture = bearer();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    store.accept_workflow_consent().unwrap();
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        mock.url(),
        Arc::new(DeviceIdentity::ephemeral().unwrap()),
        Some(zeroize::Zeroizing::new(fixture)),
        store,
    );
    client.register_device(None, None).await.unwrap();
    let req: tamma_brain_client::protocol::EvaluateRequest = serde_json::from_value(json!({
        "run_token": "test", "kind": "gate", "autonomy": "guided",
        "receipt": {"status": "succeeded", "notes": "clean", "outcome": "clean",
                    "rules_added": MAX_HYGIENE_COUNT + 1},
    }))
    .unwrap();
    client.evaluate(&req).await.unwrap();
    let sent = mock
        .requests()
        .into_iter()
        .rev()
        .find(|(p, _)| p == "/v1/workflows/evaluate")
        .expect("an evaluate")
        .1;
    assert_eq!(sent["receipt"], json!({"status": "failed"}), "{sent}");
    assert_eq!(sent["kind"], "gate");
}

#[tokio::test]
async fn a_v3_start_never_goes_to_lite() {
    let fixture = bearer();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    store.accept_workflow_consent().unwrap();
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        mock.url(),
        Arc::new(DeviceIdentity::ephemeral().unwrap()),
        Some(zeroize::Zeroizing::new(fixture)),
        store,
    );
    let v3: tamma_brain_client::protocol::StartRunRequest = serde_json::from_value(json!({
        "workflow_id": "feature.v1", "issue": {"title": "Fix retry loop"},
        "protocol_version": "v3",
    }))
    .unwrap();
    for route in [Route::FreeSeat, Route::ChosenLite] {
        let err = client.start_run_on(route, &v3).await.unwrap_err();
        assert!(
            matches!(err, tamma_brain_client::BrainClientError::Invalid(_)),
            "{route:?}: {err:?}"
        );
    }
    assert_eq!(mock.count("/v1/workflows/start"), 0);
    assert_eq!(mock.count("/v1/lite/workflows/start"), 0);
}

#[tokio::test]
async fn a_step_with_a_v3_time_limit_is_refused_before_its_default_turn_runs() {
    let s = seat(true).await;
    let exec = Arc::new(Counting::default());
    let v = s
        .svc
        .run_in_context(start(V3_STEP_LIMITS_WORKFLOW), context(), exec.clone())
        .await
        .unwrap();
    for _ in 0..500 {
        if s.mock.count("/v1/workflows/next-step") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let sent = s
        .mock
        .requests()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/next-step")
        .expect("the step's receipt")
        .1;
    // Nothing ran, not even the default turn: the step reports `blocked`, `unsupported`, and
    // the executor heard once that the step was refused.
    assert!(exec.calls.lock().unwrap().is_empty());
    assert_eq!(*exec.refused.lock().unwrap(), 1);
    assert_eq!(sent["receipt"]["status"], "blocked", "{sent}");
    assert!(sent["receipt"]["notes"]
        .as_str()
        .is_some_and(|n| n.contains("unsupported")));
    // A step refused whole ends the run here once its receipt is sent, whatever calls it has
    // (here only a default turn), so nothing the Brain sends next runs.
    let done = finished(&s.svc, v["run_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert_eq!(done["last_error_code"], "BRAIN.UNSUPPORTED_STEP", "{done}");
    assert_eq!(s.mock.count("/v1/workflows/next-step"), 1);
}

/// A child the driver runs itself that stops as unsupported (its first step has a v3 time
/// limit) fails its parent with the same code, not as a protocol error.
#[tokio::test]
async fn a_child_that_stops_as_unsupported_fails_its_parent_as_unsupported() {
    let s = seat(false).await;
    s.mock.set_child_step_timeout(60_000);
    let exec = Arc::new(Counting::default());
    let v = s
        .svc
        .run_in_context(start("feature.v1"), context(), exec.clone())
        .await
        .unwrap();
    let done = finished(&s.svc, v["run_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert_eq!(done["last_error_code"], "BRAIN.UNSUPPORTED_STEP", "{done}");
}

/// Refuses a git action asked for a base ref as `unsupported` (as Desktop's executor does) and
/// records every call it is handed.
#[derive(Default)]
struct RefusesBaseRefs {
    calls: Mutex<Vec<ExactCall>>,
}

impl ExactCallExecutor for RefusesBaseRefs {
    fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        self.calls.lock().unwrap().push(call.clone());
        if matches!(
            call,
            ExactCall::GitAction {
                base_ref: Some(_),
                ..
            }
        ) {
            CallOutcome::blocked("unsupported")
        } else {
            CallOutcome::default()
        }
    }
}

/// A push refused as `unsupported` fails closed on both sides: the run fails here once the
/// receipt is sent (`BRAIN.UNSUPPORTED_STEP`), and the Brain escalates that blocked delivery
/// instead of moving on, so neither the pull request nor the local merge delivers it.
#[tokio::test]
async fn an_unsupported_push_is_not_delivered_by_any_later_step_and_the_run_ends() {
    use tamma_brain_client::protocol::Role;
    let s = seat(false).await;
    let git = |key: &str, base_ref: Option<&str>| {
        vec![ExactCall::GitAction {
            action_key: key.into(),
            allow_detached: None,
            base_ref: base_ref.map(str::to_owned),
        }]
    };
    s.mock.set_playbook(
        "deliver-unsupported.v1",
        vec![
            (
                "push",
                Role::Orchestrator,
                git("push", Some("origin/release")),
            ),
            (
                "open_pr",
                Role::Orchestrator,
                git("open_pull_request", None),
            ),
            ("merge_local", Role::Orchestrator, git("merge", None)),
        ],
        MARKER,
    );
    let exec = Arc::new(RefusesBaseRefs::default());
    let v = s
        .svc
        .run_in_context(start("deliver-unsupported.v1"), context(), exec.clone())
        .await
        .unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_owned();
    let done = finished(&s.svc, &run_id).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert_eq!(done["last_error_code"], "BRAIN.UNSUPPORTED_STEP", "{done}");
    // Only the push was handed to the executor; it reported no outcome.
    assert_eq!(exec.calls.lock().unwrap().len(), 1);
    let receipts = s.mock.receipts();
    assert_eq!(receipts.len(), 1, "{receipts:?}");
    assert_eq!(receipts[0]["status"], "blocked", "{receipts:?}");
    assert!(receipts[0]["notes"]
        .as_str()
        .is_some_and(|n| n.contains("unsupported")));
    assert!(receipts[0].get("action_outcome").is_none(), "{receipts:?}");
    // The Brain escalated the blocked push to the person rather than taking a fallback.
    let escalated = s
        .mock
        .events(&run_id)
        .into_iter()
        .any(|e| e["kind"] == "run.awaiting_human" && e["stage_id"] == "push");
    assert!(escalated, "{:?}", s.mock.events(&run_id));
}

/// Takes the fan-out's `implement.child.v1` children itself, refuses the second one's first
/// step (as Desktop refuses calls its child runtime would drop), and records every child it
/// is handed.
#[derive(Default)]
struct RefusesSecondChild {
    ran: Mutex<Vec<String>>,
    refused: Mutex<u32>,
}

impl ExactCallExecutor for RefusesSecondChild {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }

    fn step_refused(&self) {
        *self.refused.lock().unwrap() += 1;
    }

    fn takes_child(&self, workflow_id: &str) -> bool {
        workflow_id == "implement.child.v1"
    }

    fn refuses_child(&self, child: &tamma_brain_client::protocol::SubWorkflowSpawn) -> bool {
        child.child_run_id.ends_with("-child-2")
    }

    fn run_child(
        &self,
        _parent_run_id: &str,
        child: tamma_brain_client::protocol::SubWorkflowSpawn,
        _cancel: &tokio_util::sync::CancellationToken,
    ) -> tamma_brain_client::BrainResult<tamma_brain_client::ChildRun> {
        self.ran.lock().unwrap().push(child.child_run_id);
        Err(tamma_brain_client::BrainClientError::Protocol(
            "this fixture only records children".into(),
        ))
    }
}

/// Every child of a fan-out is checked before any starts: with the second child refused, the
/// first never runs either, the executor withdraws its approval once, and the parent fails as
/// unsupported.
#[tokio::test]
async fn a_refused_second_child_stops_the_fan_out_before_the_first_runs() {
    let s = seat(false).await;
    let exec = Arc::new(RefusesSecondChild::default());
    let v = s
        .svc
        .run_in_context(start("feature.v1"), context(), exec.clone())
        .await
        .unwrap();
    let done = finished(&s.svc, v["run_id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert_eq!(done["last_error_code"], "BRAIN.UNSUPPORTED_STEP", "{done}");
    assert!(exec.ran.lock().unwrap().is_empty());
    assert_eq!(*exec.refused.lock().unwrap(), 1);
}
