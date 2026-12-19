//! Protocol v3 starts against the loopback Brain (D14-1): with the rollout gate on, a
//! full-Brain start asks for v3 with `full_v3`, the run is recorded under the workflow Brain
//! resolved (never `auto`), and a preflight `await_human` pauses the run at once, with no step
//! run before the answer. With the gate off the start stays on v2.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tamma_brain_client::mock::{MockBrain, V3_AUTO_RESOLVED};
use tamma_brain_client::protocol::{ExactCall, RunContext, RunOrigin};
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, Engine, ExactCallExecutor,
    RegisterParams, RetryPolicy, RunIdParams, RunPendingParams, RunRespondParams, RunStartParams,
    SetSessionParams, StepContext,
};

const MARKER: &str = "SENTINEL-V3-START";

#[derive(Default)]
struct Counting {
    calls: Mutex<Vec<String>>,
}

impl ExactCallExecutor for Counting {
    fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        self.calls.lock().unwrap().push(call.kind().to_owned());
        CallOutcome::default()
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

    // Paused on the preflight question with no step run and no dummy next-step.
    let pending = first_wait(&s.svc, &run_id).await;
    assert_eq!(pending["status"], "awaiting_human");
    assert_eq!(pending["pending"][0]["wait_id"], "wait-1");
    assert!(exec.calls.lock().unwrap().is_empty());
    assert_eq!(s.mock.count("/v1/workflows/next-step"), 0);

    // Recorded under the workflow Brain resolved, never `auto`.
    let record = s.svc.store().run(&run_id).unwrap().expect("a run row");
    assert_eq!(record.workflow_id, V3_AUTO_RESOLVED);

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
