//! Every playbook start is v2 with a run context and every capability (#1087): a store flow
//! that needs a capability starts from chat, one with an approval asks the person, and the
//! seat's engine is kept (only the requirements → issue-cycle hand-off is pinned to Full).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{
    AwaitHumanDirective, ExactCall, HumanWaitKind, ModelTier, Role, RunContext, RunOrigin,
    WaitOption, CAPABILITY_CALLS_AND_FILL, PROTOCOL_VERSION, PROTOCOL_VERSION_V2,
    START_CAPABILITIES,
};
use tamma_brain_client::service::RunPendingParams;
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, Engine, ExactCallExecutor,
    RegisterParams, RetryPolicy, RunStartParams, SetSessionParams, StepContext,
};

const MARKER: &str = "SENTINEL-EVERY-START-V2";
const STORE_FLOW: &str = "store-fill.v1";
const APPROVAL_FLOW: &str = "store-approve.v1";

/// Records the stage of every call it runs.
#[derive(Default)]
struct Stages(Mutex<Vec<String>>);

impl Stages {
    fn seen(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl ExactCallExecutor for Stages {
    fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        self.0.lock().unwrap().push(ctx.directive.stage_id.clone());
        CallOutcome {
            tests_passed: Some(true),
            lint_passed: Some(true),
            ..Default::default()
        }
    }
}

fn bearer(tier: &str) -> String {
    let claims =
        tamma_brain_client::device::b64e(format!(r#"{{"seat_tier":"{tier}"}}"#).as_bytes());
    ["h.", claims.as_str(), ".s"].concat()
}

struct Seat {
    svc: BrainService,
    mock: MockBrain,
    _dir: tempfile::TempDir,
}

/// A registered `tier` seat that chose `engine`.
async fn seat(tier: &str, engine: Engine) -> Seat {
    let fixture = bearer(tier);
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.event_poll = Duration::from_millis(20);
    let svc = BrainService::open(cfg, Arc::new(Stages::default())).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: Some(engine),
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

fn start(workflow: &str, wait: bool) -> RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": workflow,
        "issue": {"title": "Tidy the parser"},
        "client_request_id": format!("cid-{workflow}"),
        "wait": wait,
    }))
    .unwrap()
}

/// A chat thread's context, as `ChatPlanner` sends it (salted ids).
fn thread() -> RunContext {
    RunContext {
        device_id: "dev-1".into(),
        thread_id: format!("t-{}", "a".repeat(32)),
        project_id: Some(format!("p-{}", "b".repeat(32))),
        request_id: Some(format!("r-{}", "c".repeat(32))),
        origin: RunOrigin::Chat,
    }
}

fn turn(role: Role) -> ExactCall {
    ExactCall::ProviderTurn {
        role,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read".into()],
        max_turns: Some(3),
        timeout_ms: None,
        skill: None,
    }
}

/// The next start is refused as the server refuses a `client_request_id` it holds for
/// another request body: the server's own wire message, word for word (tamma-brain-core
/// `Error::Conflict` displays as `conflict: <text>`).
fn refuse_as_reused(mock: &MockBrain) {
    mock.inject_with_message(
        "/v1/workflows/start",
        409,
        tamma_brain_client::protocol::ErrorCode::Conflict,
        "conflict: client_request_id reused with a different request",
    );
}

fn start_bodies(mock: &MockBrain) -> Vec<Value> {
    mock.requests()
        .into_iter()
        .filter(|(p, _)| p.ends_with("/workflows/start"))
        .map(|(_, b)| b)
        .collect()
}

/// The start is v2, with every capability and a run context of bounded opaque ids (no path,
/// no folder or project name).
fn assert_v2_start(body: &Value, names: &[&str]) {
    assert_start(body, &START_CAPABILITIES, names);
}

/// The start is v2, declares exactly `capabilities` and has a run context of bounded opaque
/// ids that both engines take.
fn assert_start(body: &Value, capabilities: &[&str], names: &[&str]) {
    assert!(
        body["protocol_version"] == PROTOCOL_VERSION_V2,
        "the start is not v2"
    );
    assert!(
        body["capabilities"] == serde_json::to_value(capabilities).unwrap(),
        "the start does not declare its capabilities"
    );
    // What both engines take (Lite parses with `deny_unknown_fields`; the cell checks lengths):
    // at most 64 names of at most 32 characters, and only the five context fields.
    let caps = body["capabilities"].as_array().expect("a capability list");
    assert!(caps.len() <= 64, "more than 64 capabilities");
    assert!(
        caps.iter().all(|c| c
            .as_str()
            .is_some_and(|c| !c.is_empty() && c.chars().count() <= 32)),
        "a capability name is empty or longer than 32 characters"
    );
    let fields = body["run_context"]
        .as_object()
        .expect("the start has a run_context");
    assert!(
        fields.keys().all(|k| matches!(
            k.as_str(),
            "device_id" | "thread_id" | "project_id" | "request_id" | "origin"
        )),
        "the run context has a field Lite refuses"
    );
    assert!(
        fields["device_id"].is_string() && fields["thread_id"].is_string(),
        "the run context lacks device_id or thread_id"
    );
    assert!(
        matches!(
            fields["origin"].as_str(),
            Some("chat" | "issue" | "connector")
        ),
        "the run context's origin is not chat, issue or connector"
    );
    let ctx: RunContext =
        serde_json::from_value(body["run_context"].clone()).expect("the start has a run_context");
    assert!(ctx.is_bounded(), "the run context is not bounded");
    let wire = body["run_context"].to_string();
    assert!(
        !wire.contains('/') && !wire.contains('\\'),
        "the run context holds a path"
    );
    for name in names {
        assert!(!wire.contains(name), "the run context holds a name");
    }
}

async fn pending_count(svc: &BrainService, run_id: &str) -> u64 {
    for _ in 0..200 {
        let v = svc
            .run_pending(RunPendingParams {
                run_id: Some(run_id.to_owned()),
            })
            .unwrap();
        let n = v["count"].as_u64().unwrap_or(0);
        if n > 0 {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    0
}

async fn finished(svc: &BrainService, run_id: &str) -> Value {
    for _ in 0..200 {
        let v = svc
            .run_status(tamma_brain_client::service::RunIdParams {
                run_id: run_id.to_owned(),
            })
            .unwrap();
        if v["active"] == false && v["status"] != "running" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the run did not finish");
}

/// A store flow the cell admits only for a client that declares `calls_and_fill` starts from
/// chat, on either engine. Before #1087 a chat start sent no capabilities: `422`.
#[tokio::test]
async fn a_store_flow_that_needs_a_capability_starts_from_chat() {
    for (tier, engine) in [("pro", Engine::Full), ("free", Engine::Lite)] {
        let s = seat(tier, engine).await;
        s.mock
            .set_required_capabilities(STORE_FLOW, &[CAPABILITY_CALLS_AND_FILL]);
        let exec = Arc::new(Stages::default());
        let v = s
            .svc
            .run_from_chat_gated(start(STORE_FLOW, true), Some(thread()), exec, None)
            .await;
        let v = match v {
            Ok(v) => v,
            Err(e) => panic!("the store flow was refused: {}", e.stable_code()),
        };
        assert!(
            v["status"] == "completed",
            "the store flow did not complete"
        );
        let bodies = start_bodies(&s.mock);
        assert!(bodies.len() == 1, "expected one start");
        assert_v2_start(&bodies[0], &[]);
        assert!(
            bodies[0]["run_context"] == serde_json::to_value(thread()).unwrap(),
            "the chat start did not send its thread's context"
        );
    }
}

fn approval() -> AwaitHumanDirective {
    AwaitHumanDirective {
        wait_id: "w-push".into(),
        step_seq: 2,
        stage_id: "deliver".into(),
        kind: HumanWaitKind::ActionApproval,
        reason_code: Some("action_needs_approval".into()),
        question: "Push the branch?".into(),
        options: vec![
            WaitOption {
                id: "approve".into(),
                label: "Approve".into(),
                orchestrator: false,
            },
            WaitOption {
                id: "deny".into(),
                label: "Deny".into(),
                orchestrator: false,
            },
        ],
        action_key: Some("push".into()),
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        binds: None,
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: None,
    }
}

/// A store flow with an approval, started from chat, asks the person: the card is pending and
/// the delivery waits for the answer. Before #1087 the cell refused the start.
#[tokio::test]
async fn a_store_flow_with_an_approval_started_from_chat_asks_the_person() {
    let s = seat("pro", Engine::Full).await;
    s.mock
        .set_required_capabilities(APPROVAL_FLOW, &[CAPABILITY_CALLS_AND_FILL]);
    s.mock.set_playbook(
        APPROVAL_FLOW,
        vec![
            ("plan", Role::Planner, vec![turn(Role::Planner)]),
            ("deliver", Role::Implementer, vec![turn(Role::Implementer)]),
        ],
        MARKER,
    );
    s.mock
        .set_playbook_waits(APPROVAL_FLOW, vec![("plan", approval())]);
    let exec = Arc::new(Stages::default());
    let v = s
        .svc
        .run_from_chat_gated(
            start(APPROVAL_FLOW, false),
            Some(thread()),
            exec.clone(),
            None,
        )
        .await;
    let v = match v {
        Ok(v) => v,
        Err(e) => panic!("the approval flow was refused: {}", e.stable_code()),
    };
    let run_id = v["run_id"].as_str().unwrap().to_owned();
    assert!(
        pending_count(&s.svc, &run_id).await == 1,
        "no card for the person"
    );
    let pending = s
        .svc
        .run_pending(RunPendingParams {
            run_id: Some(run_id.clone()),
        })
        .unwrap();
    assert!(
        pending["pending"][0]["kind"] == "action_approval",
        "the card is not an action approval"
    );
    assert!(
        !exec.seen().iter().any(|s| s == "deliver"),
        "the delivery ran before the person answered"
    );
    assert!(
        s.mock.count("/v1/workflows/respond") == 0,
        "the run answered its own approval"
    );
    let answer: tamma_brain_client::service::RunRespondParams = serde_json::from_value(json!({
        "run_id": run_id, "wait_id": "w-push", "choice": "approve", "answered_by": "user",
    }))
    .unwrap();
    s.svc.run_respond(answer).await.unwrap();
    let done = finished(&s.svc, &run_id).await;
    assert!(
        done["status"] == "completed",
        "the approved run did not complete"
    );
    assert!(
        exec.seen().iter().any(|s| s == "deliver"),
        "the approved delivery did not run"
    );
}

/// The driver asks the person for an `await_human` directive on a v1-shaped answer
/// (`protocol_version: "v1"`) just as on a v2 one: the response's version is not read.
#[tokio::test]
async fn an_await_human_on_a_v1_shaped_answer_asks_the_person_the_same_way() {
    let s = seat("pro", Engine::Full).await;
    let v = s
        .svc
        .run_start(start("await-human.v1", false))
        .await
        .unwrap();
    let run_id = v["run_id"].as_str().unwrap().to_owned();
    assert!(
        pending_count(&s.svc, &run_id).await == 1,
        "no card for the person"
    );
    let asked: Vec<Value> = s
        .mock
        .responses()
        .into_iter()
        .filter(|(p, b)| p == "/v1/workflows/next-step" && b["decision"]["kind"] == "await_human")
        .map(|(_, b)| b)
        .collect();
    assert!(asked.len() == 1, "expected one await_human answer");
    assert!(
        asked[0]["protocol_version"] == PROTOCOL_VERSION,
        "the await_human answer is not v1-shaped"
    );
    assert!(PROTOCOL_VERSION == "v1");
    let answer: tamma_brain_client::service::RunRespondParams = serde_json::from_value(json!({
        "run_id": run_id, "wait_id": "wait-1", "choice": "approve", "answered_by": "user",
    }))
    .unwrap();
    s.svc.run_respond(answer).await.unwrap();
    let done = finished(&s.svc, &run_id).await;
    assert!(
        done["status"] == "completed",
        "the answered run did not complete"
    );
}

/// A start with no work row behind it (a chat start without the workflow store, the
/// service's own `run_start`) makes a context of its own: this device, a thread id of its
/// own, origin `issue`; the same `client_request_id` gives the same context, so the server
/// can replay it. `brain.run.start` sends its row's context (`tammad` `brain_catalog`).
#[tokio::test]
async fn a_start_with_no_work_row_sends_a_context_of_its_own() {
    let s = seat("pro", Engine::Full).await;
    s.svc.run_start(start("simple.v1", true)).await.unwrap();
    s.svc
        .run_from_chat_gated(
            start("simple.v1", true),
            None,
            Arc::new(Stages::default()),
            None,
        )
        .await
        .unwrap();
    let mut no_cid = start("simple.v1", true);
    no_cid.client_request_id = None;
    s.svc.run_start(no_cid).await.unwrap();
    let bodies = start_bodies(&s.mock);
    assert!(bodies.len() == 3, "expected three starts");
    let device = s.svc.device().unwrap().device_id().to_owned();
    for b in &bodies {
        assert_v2_start(b, &[]);
        assert!(
            b["run_context"]["device_id"] == device.as_str(),
            "not this device"
        );
        assert!(b["run_context"]["origin"] == "issue", "not origin issue");
        assert!(
            b["run_context"].get("project_id").is_none(),
            "a start with no work row names a project"
        );
    }
    assert!(
        bodies[0]["run_context"] == bodies[1]["run_context"],
        "the same client_request_id gave another context"
    );
    assert!(
        bodies[2]["run_context"]["thread_id"] != bodies[0]["run_context"]["thread_id"],
        "a start without a client_request_id reused a thread id"
    );
}

/// A seat that chose Lite starts a chat run with a thread context on Lite; only the hand-off
/// is pinned to the full Brain.
#[tokio::test]
async fn a_lite_seat_starts_on_lite_and_only_the_hand_off_pins_full() {
    let s = seat("pro", Engine::Lite).await;
    s.svc
        .run_from_chat_gated(
            start("simple.v1", true),
            Some(thread()),
            Arc::new(Stages::default()),
            None,
        )
        .await
        .unwrap();
    s.svc.run_start(start("feature.v1", true)).await.unwrap();
    assert!(
        s.mock.count("/v1/lite/workflows/start") == 2,
        "a Lite seat's starts did not go to Lite"
    );
    assert!(
        s.mock.count("/v1/workflows/start") == 0,
        "a Lite seat's start went to the full Brain"
    );
    // The full Brain needs this device too before the hand-off.
    s.svc
        .run_in_context_gated(
            start("feature.v1", true),
            thread(),
            Arc::new(Stages::default()),
            None,
        )
        .await
        .unwrap();
    assert!(
        s.mock.count("/v1/workflows/start") == 1,
        "the hand-off did not go to the full Brain"
    );
    for b in start_bodies(&s.mock) {
        assert_v2_start(&b, &[]);
    }
}

/// Debug, coding and requirements starts are v2 with a run context both engines take, and
/// declare the same capabilities as every other start.
#[tokio::test]
async fn devrun_and_requirements_starts_declare_every_capability() {
    let s = seat("pro", Engine::Full).await;
    s.svc
        .requirements_start(thread(), "req-shape-1")
        .await
        .unwrap();
    for wf in [
        tamma_brain_client::devruns::DESKTOP_DEBUG_WORKFLOW_ID,
        tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID,
    ] {
        // The body is what is checked; the mock runs a devrun only with a policy set.
        let _ = s
            .svc
            .devrun_start(wf, thread(), &[], &format!("dev-shape-{wf}"))
            .await;
    }
    let bodies = start_bodies(&s.mock);
    assert!(bodies.len() == 3, "expected three starts");
    for b in &bodies {
        assert_v2_start(b, &[]);
    }
}

/// A requirements or devrun start an earlier version sent under the same `client_request_id`
/// with another body gets `409 conflict`: it starts once more under the derived id.
#[tokio::test]
async fn devrun_and_requirements_starts_refused_for_a_reused_request_id_start_under_a_derived_id() {
    let s = seat("pro", Engine::Full).await;
    refuse_as_reused(&s.mock);
    if let Err(e) = s.svc.requirements_start(thread(), "req-reused").await {
        panic!(
            "the requirements start was not recovered: {}",
            e.stable_code()
        );
    }
    refuse_as_reused(&s.mock);
    // The body is what is checked; the mock runs a devrun only with a policy set.
    let _ = s
        .svc
        .devrun_start(
            tamma_brain_client::devruns::DESKTOP_DEBUG_WORKFLOW_ID,
            thread(),
            &[],
            "dev-reused",
        )
        .await;
    let bodies = start_bodies(&s.mock);
    assert!(bodies.len() == 2, "expected one accepted start of each");
    // `v2-` + sha256("v2-start\n" + the old id)[..32].
    for (b, derived) in bodies.iter().zip([
        "v2-c2228c07997e5c522e8f9a55adc3c789",
        "v2-67438b8cb9df21b189ffaf9868d21294",
    ]) {
        assert!(
            b["client_request_id"] == derived,
            "the retry did not use the derived id"
        );
        assert_v2_start(b, &[]);
    }
}

/// A start whose `client_request_id` an earlier version sent with another body (v1, no run
/// context) and that ended before its run was bound gets `409 conflict`: it starts once more
/// under an id derived from it, and a second refusal fails the start (no loop).
#[tokio::test]
async fn a_start_refused_for_a_reused_request_id_starts_once_under_a_derived_id() {
    use tamma_brain_client::protocol::ErrorCode;
    let s = seat("pro", Engine::Full).await;
    s.mock.enable_idempotent_start_replay();
    refuse_as_reused(&s.mock);
    let v = s
        .svc
        .run_from_chat_gated(
            start("simple.v1", true),
            Some(thread()),
            Arc::new(Stages::default()),
            None,
        )
        .await;
    let v = match v {
        Ok(v) => v,
        Err(e) => panic!("the start was not recovered: {}", e.stable_code()),
    };
    assert!(
        v["status"] == "completed",
        "the recovered start did not complete"
    );
    let bodies = start_bodies(&s.mock);
    assert!(bodies.len() == 1, "expected one accepted start");
    let cid = bodies[0]["client_request_id"].as_str().unwrap_or_default();
    // `v2-` + sha256("v2-start\ncid-simple.v1")[..32].
    assert!(
        cid == "v2-c81bd9703ef5e214adf17cc6ed8d5eef",
        "the retry did not use the derived id"
    );
    assert_v2_start(&bodies[0], &[]);

    // The same start again derives the same id, and the server replays its one run: it is
    // not driven a second time.
    let steps = || {
        s.mock
            .requests()
            .iter()
            .filter(|(p, _)| p.ends_with("/workflows/next-step"))
            .count()
    };
    let steps_before = steps();
    refuse_as_reused(&s.mock);
    let mut again = start("simple.v1", true);
    again.client_request_id = Some("cid-simple.v1".into());
    let replayed = match s
        .svc
        .run_from_chat_gated(again, Some(thread()), Arc::new(Stages::default()), None)
        .await
    {
        Ok(v) => v,
        Err(e) => panic!("the repeat was not recovered: {}", e.stable_code()),
    };
    let bodies = start_bodies(&s.mock);
    assert!(
        bodies.last().unwrap()["client_request_id"] == cid,
        "a repeat derived another id"
    );
    assert!(
        replayed["run_id"] == v["run_id"],
        "the repeat started another server run"
    );
    assert!(steps() == steps_before, "the replayed run was driven again");

    // Refused twice: the start fails.
    refuse_as_reused(&s.mock);
    refuse_as_reused(&s.mock);
    let e = s
        .svc
        .run_from_chat_gated(
            start("other.v1", true),
            Some(thread()),
            Arc::new(Stages::default()),
            None,
        )
        .await
        .unwrap_err();
    assert!(e.code() == Some(ErrorCode::Conflict), "not the conflict");
}

/// Any other `409 conflict` on a start (a cell's own, a concurrent placement) is the start's
/// answer: it is not re-sent under another id.
#[tokio::test]
async fn another_conflict_on_a_start_is_its_answer_and_not_re_sent() {
    use tamma_brain_client::protocol::ErrorCode;
    let s = seat("pro", Engine::Full).await;
    s.mock.inject_with_message(
        "/v1/workflows/start",
        409,
        ErrorCode::Conflict,
        "conflict: needs_newer_cell",
    );
    let e = match s
        .svc
        .run_from_chat_gated(
            start("simple.v1", true),
            Some(thread()),
            Arc::new(Stages::default()),
            None,
        )
        .await
    {
        Ok(_) => panic!("the conflict was not the start's answer"),
        Err(e) => e,
    };
    assert!(e.code() == Some(ErrorCode::Conflict), "not the conflict");
    assert!(
        start_bodies(&s.mock).is_empty(),
        "the start was sent again after another conflict"
    );
    s.mock.inject_with_message(
        "/v1/workflows/start",
        409,
        ErrorCode::Conflict,
        "conflict: needs_newer_cell",
    );
    let e = match s
        .svc
        .requirements_start(thread(), "req-other-conflict")
        .await
    {
        Ok(_) => panic!("the requirements start was recovered from another conflict"),
        Err(e) => e,
    };
    assert!(e.code() == Some(ErrorCode::Conflict), "not the conflict");
    assert!(
        start_bodies(&s.mock).is_empty(),
        "the requirements start was sent again after another conflict"
    );
}
