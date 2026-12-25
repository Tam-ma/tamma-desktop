//! The Tamma AI engine a seat's runs use, against the loopback Brain: a free seat always goes
//! to Lite through the ordinary paths; a paid seat goes to the full Brain by default, or to
//! `/v1/lite/devices/register` and `/v1/lite/workflows/start` when it chose Lite. Each run is
//! reported once with the engine it started on.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{ExactCall, RunContext, RunOrigin};
use tamma_brain_client::service::EngineUse;
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, Engine, ExactCallExecutor,
    RegisterParams, RetryPolicy, RunStartParams, SetSessionParams, StepContext,
};

const MARKER: &str = "SENTINEL-ENGINE-CHOICE";

struct Ok;

impl ExactCallExecutor for Ok {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        CallOutcome {
            tests_passed: Some(true),
            lint_passed: Some(true),
            ..Default::default()
        }
    }
}

fn bearer(tier: &str) -> String {
    let claims = tamma_brain_client::device::b64e(
        format!(r#"{{"seat_tier":"{tier}","tid":"t1","sub":"s1"}}"#).as_bytes(),
    );
    ["h.", claims.as_str(), ".s"].concat()
}

fn configure(engine: Option<Engine>) -> ConfigureParams {
    ConfigureParams {
        tamma_ai_enabled: None,
        brain_url: None,
        engine,
    }
}

struct Seat {
    svc: BrainService,
    mock: MockBrain,
    used: Arc<Mutex<Vec<EngineUse>>>,
    _dir: tempfile::TempDir,
}

/// Tamma AI on with the notice accepted, `engine` chosen, then signed in as a `tier` seat
/// (sign-in itself does not register here).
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
    let used = Arc::new(Mutex::new(Vec::new()));
    let sink = used.clone();
    let svc = BrainService::open(cfg, Arc::new(Ok))
        .unwrap()
        .with_engine_observer(Arc::new(move |u: &EngineUse| {
            sink.lock().unwrap().push(u.clone());
        }));
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: Some(engine),
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    let session: SetSessionParams = serde_json::from_value(json!({"seat_jwt": fixture})).unwrap();
    svc.set_session(session).await.unwrap();
    Seat {
        svc,
        mock,
        used,
        _dir: dir,
    }
}

fn start(workflow: &str) -> RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": workflow,
        "issue": {"title": "Fix retry loop"},
        "wait": true,
    }))
    .unwrap()
}

fn context() -> RunContext {
    RunContext {
        device_id: "dev-1".into(),
        thread_id: "t-0123".into(),
        project_id: None,
        request_id: None,
        origin: RunOrigin::Chat,
    }
}

const ORDINARY: [&str; 2] = ["/v1/devices/register", "/v1/workflows/start"];
const LITE: [&str; 2] = ["/v1/lite/devices/register", "/v1/lite/workflows/start"];

#[tokio::test]
async fn a_free_seat_uses_lite_through_the_ordinary_paths_whatever_the_choice() {
    for choice in [Engine::Full, Engine::Lite] {
        let s = seat("free", choice).await;
        let st = s.svc.status().unwrap();
        assert_eq!(st["engine"], "lite", "{st}");
        assert_eq!(st["engine_choice"], choice.as_str());
        assert_eq!(st["engine_choosable"], false);

        let reg = s
            .svc
            .register_device(RegisterParams::default())
            .await
            .unwrap();
        assert_eq!(reg["engine"], "lite");
        let v = s.svc.run_start(start("feature.v1")).await.unwrap();
        assert_eq!(v["status"], "completed", "{v}");

        for p in ORDINARY {
            assert_eq!(s.mock.count(p), 1, "{p}");
        }
        for p in LITE {
            assert_eq!(s.mock.count(p), 0, "{p}");
        }
        let used = s.used.lock().unwrap().clone();
        assert_eq!(used.len(), 1);
        assert_eq!(used[0].engine, Engine::Lite);
        assert_eq!(used[0].requested, Engine::Lite);
        assert_eq!(used[0].workflow_id, "feature.v1");
        assert_eq!(used[0].run_id, v["run_id"].as_str().unwrap());
        // Lite does not gather requirements: they are gathered on this computer.
        assert!(!s.svc.requirements_available());
    }
}

#[tokio::test]
async fn a_paid_seat_on_the_full_brain_uses_the_ordinary_paths() {
    for tier in ["pro", "team", "enterprise"] {
        let s = seat(tier, Engine::Full).await;
        let st = s.svc.status().unwrap();
        assert_eq!(st["engine"], "full");
        assert_eq!(st["engine_choosable"], true);
        let reg = s
            .svc
            .register_device(RegisterParams::default())
            .await
            .unwrap();
        assert_eq!(reg["engine"], "full");
        let v = s.svc.run_start(start("feature.v1")).await.unwrap();
        assert_eq!(v["status"], "completed", "{v}");
        assert!(s.svc.requirements_available());
        let req = s.svc.requirements_start(context(), "req-1").await.unwrap();

        assert_eq!(s.mock.count("/v1/devices/register"), 1);
        assert_eq!(s.mock.count("/v1/workflows/start"), 2);
        for p in LITE {
            assert_eq!(s.mock.count(p), 0, "{p}");
        }
        let used = s.used.lock().unwrap().clone();
        assert_eq!(used.len(), 2);
        assert!(used
            .iter()
            .all(|u| u.engine == Engine::Full && u.requested == Engine::Full));
        assert_eq!(used[1].workflow_id, "desktop-requirements");
        assert_eq!(used[1].run_id, req.run_id);
    }
}

#[tokio::test]
async fn a_paid_seat_that_chose_lite_registers_and_starts_on_the_lite_paths() {
    let s = seat("pro", Engine::Lite).await;
    let st = s.svc.status().unwrap();
    assert_eq!(st["engine"], "lite");
    assert_eq!(st["engine_choice"], "lite");
    assert_eq!(st["engine_choosable"], true);
    assert_eq!(st["device_registered"], false);

    let reg = s
        .svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    assert_eq!(reg["engine"], "lite");
    let st = s.svc.status().unwrap();
    assert_eq!(st["device_registered"], true);
    // Also registered with the full Brain: GitHub updates and requirements are served there.
    assert_eq!(st["full_registered"], true);
    let v = s.svc.run_start(start("feature.v1")).await.unwrap();
    assert_eq!(v["status"], "completed", "{v}");

    // Registration and start take the Lite paths (the mock checks each proof names the path
    // it was sent to); the rest of the run uses the ordinary ones.
    for p in LITE {
        assert_eq!(s.mock.count(p), 1, "{p}");
    }
    assert_eq!(s.mock.count("/v1/devices/register"), 1);
    assert_eq!(s.mock.count("/v1/workflows/start"), 0);
    assert!(s.mock.count("/v1/workflows/next-step") > 0);
    assert!(s
        .mock
        .seen()
        .iter()
        .filter(|x| x.path.starts_with("/v1/lite/"))
        .all(|x| x.path.ends_with("/start") || x.path.ends_with("/register")));

    let used = s.used.lock().unwrap().clone();
    assert_eq!(used.len(), 1);
    assert_eq!(used[0].engine, Engine::Lite);
    assert_eq!(used[0].requested, Engine::Lite);

    // No requirements run starts on Lite, and nothing is sent for one.
    assert!(!s.svc.requirements_available());
    let before = s.mock.request_count();
    assert!(s.svc.requirements_start(context(), "req-1").await.is_err());
    assert_eq!(s.mock.request_count(), before);
}

#[tokio::test]
async fn switching_the_engine_registers_on_the_new_route_once() {
    let s = seat("pro", Engine::Full).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    assert_eq!(s.mock.count("/v1/devices/register"), 1);

    // Choosing Lite registers this device on Lite's own registry.
    let st = s
        .svc
        .configure_and_register(configure(Some(Engine::Lite)))
        .await
        .unwrap();
    assert_eq!(st["engine"], "lite", "{st}");
    assert_eq!(st["device_registered"], true, "{st}");
    assert!(st.get("auto_register_error").is_none(), "{st}");
    assert_eq!(s.mock.count("/v1/lite/devices/register"), 1);

    // Back to full: already registered there, nothing is sent; and choosing Lite again
    // registers nothing more either.
    let before = s.mock.request_count();
    let st = s
        .svc
        .configure_and_register(configure(Some(Engine::Full)))
        .await
        .unwrap();
    assert_eq!(st["engine"], "full");
    assert_eq!(st["device_registered"], true);
    s.svc
        .configure_and_register(configure(Some(Engine::Lite)))
        .await
        .unwrap();
    assert_eq!(s.mock.request_count(), before);

    // Signing out voids both registrations.
    s.svc.clear_session().unwrap();
    let st = s.svc.store().settings().unwrap();
    assert!(!st.device_registered && !st.lite_device_registered);
}

#[tokio::test]
async fn choosing_an_engine_signed_out_or_with_tamma_ai_off_sends_nothing() {
    let fixture = bearer("pro");
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(BrainConfig::new(dir.path().join("brain")), Arc::new(Ok)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: None,
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    let st = svc
        .configure_and_register(configure(Some(Engine::Lite)))
        .await
        .unwrap();
    assert_eq!(st["engine_choice"], "lite");
    // Signed out, the stored tier is free: Lite whatever the choice.
    assert_eq!(st["engine"], "lite");
    assert_eq!(mock.request_count(), 0);
}

/// Reconciling with `/v1/workflows/active` (full Brain only): a requirements run started on
/// the full Brain is still listed and continued after the seat chose Lite for new runs, and a
/// seat registered only on Lite asks the full Brain nothing.
#[tokio::test]
async fn reconciling_lists_full_brain_runs_after_choosing_lite() {
    use tamma_brain_client::protocol::ActiveRunsRequest;
    let s = seat("pro", Engine::Full).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    let started = s.svc.requirements_start(context(), "req-1").await.unwrap();
    s.svc
        .configure_and_register(configure(Some(Engine::Lite)))
        .await
        .unwrap();
    assert!(!s.svc.requirements_available());
    let active = s
        .svc
        .requirements_active(&ActiveRunsRequest {
            device_id: Some("dev-1".into()),
            thread_id: None,
            project_id: None,
        })
        .await
        .unwrap();
    assert!(
        active.runs.iter().any(|r| r.run_id == started.run_id),
        "{:?}",
        active.runs.iter().map(|r| &r.run_id).collect::<Vec<_>>()
    );
    assert_eq!(s.mock.count("/v1/workflows/active"), 1);
    // Ending it still goes to the ordinary cancel path (the router routes it by token).
    s.svc.requirements_cancel(&started.run_token).await.unwrap();
    assert_eq!(s.mock.count("/v1/workflows/cancel"), 1);

    // Registered on Lite only (the full Brain registration failed or never happened).
    let lite_only = seat("pro", Engine::Lite).await;
    lite_only
        .svc
        .store()
        .set_registered_for(tamma_brain_client::Route::ChosenLite)
        .unwrap();
    assert!(lite_only.svc.check_can_run().is_ok());
    let before = lite_only.mock.request_count();
    let err = lite_only
        .svc
        .requirements_active(&ActiveRunsRequest {
            device_id: None,
            thread_id: None,
            project_id: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            tamma_brain_client::BrainClientError::DeviceNotRegistered
        ),
        "{err:?}"
    );
    assert_eq!(lite_only.mock.request_count(), before);
}

/// The hand-off from a full-Brain requirements run starts on the full Brain also after the
/// seat chose Lite, and is reported as such.
#[tokio::test]
async fn a_hand_off_stays_on_the_full_brain() {
    let s = seat("pro", Engine::Lite).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    let v = s
        .svc
        .run_in_context(start("feature.v1"), context(), Arc::new(Ok))
        .await
        .unwrap();
    assert_eq!(s.mock.count("/v1/workflows/start"), 1);
    assert_eq!(s.mock.count("/v1/lite/workflows/start"), 0);
    let used = s.used.lock().unwrap().clone();
    assert_eq!(used.len(), 1, "{used:?}");
    assert_eq!(used[0].run_id, v["run_id"].as_str().unwrap());
    assert_eq!(used[0].engine, Engine::Full);
    assert_eq!(used[0].requested, Engine::Full);
}

#[tokio::test]
async fn a_repeat_requirements_cancel_answers_halt_again_with_either_token() {
    use tamma_brain_client::protocol::{Decision, ErrorCode};
    let s = seat("pro", Engine::Full).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    let started = s.svc.requirements_start(context(), "req-c").await.unwrap();
    let first = s.svc.requirements_cancel(&started.run_token).await.unwrap();
    assert!(matches!(first.decision, Decision::Halt(_)));
    // A repeat, with the new token or with the one whose answer was lost: the same end.
    for token in [&first.run_token, &started.run_token] {
        let again = s.svc.requirements_cancel(token).await.unwrap();
        assert!(matches!(again.decision, Decision::Halt(_)));
    }
    assert_eq!(s.mock.count("/v1/workflows/cancel"), 3);
    // An old gateway's answer stays reachable for the fallback tests.
    s.mock
        .inject("/v1/workflows/cancel", 409, ErrorCode::InstanceFinished);
    let e = s
        .svc
        .requirements_cancel(&first.run_token)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(ErrorCode::InstanceFinished));
}

fn bearer_with_claims(claims_json: &str) -> String {
    let claims = tamma_brain_client::device::b64e(claims_json.as_bytes());
    ["h.", claims.as_str(), ".s"].concat()
}

#[tokio::test]
async fn free_seat_loaded_via_set_session_reports_entitlement_from_jwt_claim() {
    let cases = [
        (r#"{"seat_tier":"free","tamma_ai_enabled":true}"#, true),
        (r#"{"seat_tier":"free","tamma_ai_enabled":false}"#, false),
        (r#"{"seat_tier":"pro","tamma_ai_enabled":"true"}"#, false),
        (r#"{"seat_tier":"free"}"#, false),
        (r#"{"seat_tier":"pro"}"#, true),
    ];
    for (claims, expected_entitled) in cases {
        let jwt = bearer_with_claims(claims);
        let dir = tempfile::tempdir().unwrap();
        let svc =
            BrainService::open(BrainConfig::new(dir.path().join("brain")), Arc::new(Ok)).unwrap();
        let params: SetSessionParams = serde_json::from_value(json!({"seat_jwt": jwt})).unwrap();
        let st = svc.set_session(params).await.unwrap();
        assert_eq!(st["tamma_ai_entitled"], expected_entitled, "{claims}: {st}");
    }

    // A 4-segment token with `seat_tier: "pro"` and `tamma_ai_enabled: false` must NOT be
    // treated as entitled (even if the caller passes a `seat_tier: "pro"` hint).
    let four_seg = format!(
        "{}.extra",
        bearer_with_claims(r#"{"seat_tier":"pro","tamma_ai_enabled":false}"#)
    );
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(BrainConfig::new(dir.path().join("brain")), Arc::new(Ok)).unwrap();
    let params: SetSessionParams = serde_json::from_value(json!({
        "seat_jwt": four_seg,
        "seat_tier": "pro"
    }))
    .unwrap();
    let st = svc.set_session(params).await.unwrap();
    assert_eq!(st["tamma_ai_entitled"], false, "{st}");
}

#[tokio::test]
async fn set_session_and_configure_respect_entitlement_consent_and_retry() {
    // 1. Unentitled seat (`tamma_ai_enabled: false`): neither `set_session` with
    //    `auto_register_device: true` nor `configure_and_register` contacts the Brain.
    let unentitled_jwt = bearer_with_claims(r#"{"seat_tier":"free","tamma_ai_enabled":false}"#);
    let mock = MockBrain::start(&unentitled_jwt, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(BrainConfig::new(dir.path().join("brain")), Arc::new(Ok)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    let session: SetSessionParams = serde_json::from_value(json!({
        "seat_jwt": unentitled_jwt,
        "auto_register_device": true
    }))
    .unwrap();
    let st = svc.set_session(session).await.unwrap();
    assert_eq!(st["tamma_ai_entitled"], false, "{st}");
    assert_eq!(st["device_registered"], false, "{st}");
    svc.configure_and_register(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: None,
        engine: None,
    })
    .await
    .unwrap();
    svc.configure_and_register(configure(Some(Engine::Lite)))
        .await
        .unwrap();
    assert_eq!(mock.request_count(), 0);

    // 2. Entitled free seat (`tamma_ai_enabled: true`): `accept_workflow_consent` is pure local
    //    I/O; enabling via `configure_and_register` auto-registers, and retrying
    //    `configure_and_register(tamma_ai_enabled: Some(true))` while already enabled also
    //    retries registration after a prior miss/failure.
    let entitled_jwt = bearer_with_claims(r#"{"seat_tier":"free","tamma_ai_enabled":true}"#);
    let mock = MockBrain::start(&entitled_jwt, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(BrainConfig::new(dir.path().join("brain")), Arc::new(Ok)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(false),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    let session: SetSessionParams =
        serde_json::from_value(json!({"seat_jwt": entitled_jwt})).unwrap();
    svc.set_session(session).await.unwrap();
    // Enable before consent: zero network calls.
    let st = svc
        .configure_and_register(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: None,
            engine: None,
        })
        .await
        .unwrap();
    assert_eq!(st["tamma_ai_enabled"], true);
    assert_eq!(st["device_registered"], false);
    assert_eq!(mock.request_count(), 0, "consent not yet accepted");

    // Accepting consent is pure local state (zero network calls).
    let consent = svc.accept_workflow_consent().unwrap();
    assert_eq!(consent["accepted"], true);
    assert_eq!(
        mock.request_count(),
        0,
        "consent must make zero network calls"
    );

    // Retrying `configure_and_register(tamma_ai_enabled: Some(true))` while already enabled
    // registers on `/v1/devices/register` and allows starting a Lite run.
    let st = svc
        .configure_and_register(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: None,
            engine: None,
        })
        .await
        .unwrap();
    assert_eq!(st["tamma_ai_entitled"], true, "{st}");
    assert_eq!(st["device_registered"], true, "{st}");
    assert_eq!(st["engine"], "lite", "{st}");
    assert_eq!(mock.count("/v1/devices/register"), 1);
    assert_eq!(mock.count("/v1/lite/devices/register"), 0);
    let run = svc.run_start(start("feature.v1")).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    assert_eq!(mock.count("/v1/lite/workflows/start"), 0);
}

#[tokio::test]
async fn disabling_tamma_ai_mid_lite_registration_skips_the_second_full_post() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let (lite_arrived_tx, lite_arrived_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_lite_tx, release_lite_rx) = tokio::sync::oneshot::channel::<()>();

    let dir = tempfile::tempdir().unwrap();
    let svc = Arc::new(
        BrainService::open(BrainConfig::new(dir.path().join("brain")), Arc::new(Ok)).unwrap(),
    );
    let device_id = svc.device().unwrap().device_id().to_owned();
    let thumb = svc.device().unwrap().thumbprint();
    let server_paths = seen_paths.clone();
    let server = tokio::spawn(async move {
        let mut arrived = Some(lite_arrived_tx);
        let mut release = Some(release_lite_rx);
        while let std::result::Result::Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]);
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("")
                .to_owned();
            server_paths.lock().unwrap().push(path.clone());
            if path == "/v1/lite/devices/register" {
                if let Some(tx) = arrived.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release.take() {
                    let _ = rx.await;
                }
            }
            let body = json!({
                "device_id": device_id,
                "key_thumbprint": thumb,
                "registered_at_ms": 1_700_000_000_000u64,
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(format!("http://{addr}")),
        engine: Some(Engine::Lite),
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    let fixture = bearer("pro");
    let session: SetSessionParams = serde_json::from_value(json!({"seat_jwt": fixture})).unwrap();
    svc.set_session(session).await.unwrap();

    let svc_for_reg = svc.clone();
    let reg_task =
        tokio::spawn(async move { svc_for_reg.register_device(RegisterParams::default()).await });
    // Wait until the first POST (`/v1/lite/devices/register`) is in flight, then turn Tamma AI off.
    lite_arrived_rx.await.unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(false),
        brain_url: None,
        engine: None,
    })
    .unwrap();
    release_lite_tx.send(()).unwrap();
    reg_task.await.unwrap().unwrap();
    server.abort();

    let paths = seen_paths.lock().unwrap().clone();
    assert_eq!(
        paths,
        vec!["/v1/lite/devices/register".to_owned()],
        "turning Tamma AI off mid-flight must prevent the follow-up Full registration POST"
    );
    assert_eq!(svc.status().unwrap()["full_registered"], false);
}

#[tokio::test]
async fn requirements_question_is_answered_on_the_wait_that_produced_it() {
    use tamma_brain_client::protocol::{Decision, NextStepRequest};
    let s = seat("team", Engine::Full).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    let started = s
        .svc
        .requirements_start(context(), "retry-assess")
        .await
        .unwrap();
    assert_eq!(
        s.mock.requirements_runs(),
        std::slice::from_ref(&started.run_id)
    );
    assert_eq!(s.mock.run_context(&started.run_id), Some(json!(context())));
    let assess = s
        .svc
        .requirements_next_step(&NextStepRequest {
            run_token: started.run_token,
            step_seq: started.directive.step_seq,
            stage_id: started.directive.stage_id,
            receipt: serde_json::from_value(json!({"status":"succeeded","requirements":{}}))
                .unwrap(),
        })
        .await
        .unwrap();
    let Decision::Execute(ask) = assess.decision else {
        panic!("expected ask directive")
    };
    assert_eq!(ask.stage_id, "ask");
    let asked = s
        .svc
        .requirements_next_step(&NextStepRequest {
            run_token: assess.run_token,
            step_seq: ask.step_seq,
            stage_id: ask.stage_id,
            receipt: serde_json::from_value(json!({"status":"succeeded","requirements":{
                "questions":[{"id":"q1","text":"Choose a format","options":["text","csv"]},{"text":"How long?","options":[]}]
            }}))
            .unwrap(),
        })
        .await
        .unwrap();
    let Decision::AwaitHuman(wait) = asked.decision else {
        panic!("expected human wait")
    };
    assert_eq!(wait.questions[0].id.as_deref(), Some("q1"));
    assert_eq!(wait.questions[1].id.as_deref(), Some("q1-2"));
    let active = s
        .svc
        .requirements_active(&tamma_brain_client::protocol::ActiveRunsRequest {
            device_id: Some("dev-1".into()),
            thread_id: None,
            project_id: None,
        })
        .await
        .unwrap();
    let open = active
        .runs
        .iter()
        .find(|r| r.run_id == started.run_id)
        .unwrap()
        .wait
        .as_ref()
        .unwrap();
    assert!(open.wait_id == wait.wait_id && open.questions == wait.questions);

    let err = s
        .svc
        .requirements_respond(
            &started.run_id,
            &asked.run_token,
            "wrong-wait",
            "answer",
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.stable_code(), "BRAIN.STALE_STEP");
    let resumed = s
        .svc
        .requirements_respond(
            &started.run_id,
            &asked.run_token,
            &wait.wait_id,
            "answer",
            None,
        )
        .await
        .unwrap();
    let Decision::Execute(next) = resumed.decision else {
        panic!("expected incorporate directive")
    };
    assert_eq!(next.stage_id, "incorporate");
}

#[tokio::test]
async fn approving_requirements_hands_the_same_document_to_the_next_workflow() {
    use tamma_brain_client::protocol::{Decision, NextStepRequest};
    let s = seat("pro", Engine::Full).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    let started = s
        .svc
        .requirements_start(context(), "publish-approval")
        .await
        .unwrap();
    let assessed=s.svc.requirements_next_step(&NextStepRequest{run_token:started.run_token,step_seq:started.directive.step_seq,stage_id:started.directive.stage_id,receipt:serde_json::from_value(json!({"status":"succeeded","requirements":{"verdict":"proceed","cause_unknown":true}})).unwrap()}).await.unwrap();
    let Decision::Execute(write) = assessed.decision else {
        panic!("write step missing")
    };
    let doc = json!({"kind":"plan","sha256":"a".repeat(64),"byte_len":42});
    let written = s
        .svc
        .requirements_next_step(&NextStepRequest {
            run_token: assessed.run_token,
            step_seq: write.step_seq,
            stage_id: write.stage_id,
            receipt: serde_json::from_value(json!({"status":"succeeded","documents":[doc]}))
                .unwrap(),
        })
        .await
        .unwrap();
    let Decision::AwaitHuman(wait) = written.decision else {
        panic!("approval missing")
    };
    let approved = s
        .svc
        .requirements_respond(
            &started.run_id,
            &written.run_token,
            &wait.wait_id,
            "approve",
            None,
        )
        .await
        .unwrap();
    let Decision::Complete(done) = approved.decision else {
        panic!("completion missing")
    };
    assert!(done.next_workflow_id.as_deref() == Some("desktop-debug"));
    assert!(done
        .document
        .is_some_and(|d| d.sha256 == "a".repeat(64) && d.byte_len == 42));
}

#[tokio::test]
async fn plain_full_and_lite_starts_including_chat_advertise_optional_max_turns_on_wire() {
    use tamma_brain_client::protocol::{
        CLIENT_CAPABILITIES_HEADER, HEADER_CLIENT_CAPABILITIES, PROTOCOL_VERSION_HEADER,
        PROTOCOL_VERSION_V2,
    };

    let cases = [
        (Engine::Full, "/v1/workflows/start"),
        (Engine::Lite, "/v1/lite/workflows/start"),
    ];
    for (engine_choice, start_path) in cases {
        let s = seat("pro", engine_choice).await;
        s.svc
            .register_device(RegisterParams::default())
            .await
            .unwrap();

        // 1) Plain `run_start` without handoff context:
        let r1 = s.svc.run_start(start("feature.v1")).await.unwrap();
        assert_eq!(r1["status"], "completed", "{r1}");

        // 2) Plain `run_from_chat` without handoff context:
        let r2 = s
            .svc
            .run_from_chat(start("feature.v1"), Arc::new(Ok))
            .await
            .unwrap();
        assert_eq!(r2["status"], "completed", "{r2}");

        let start_requests: Vec<_> = s
            .mock
            .requests()
            .into_iter()
            .filter(|(path, _)| path == start_path)
            .collect();
        let start_headers: Vec<_> = s
            .mock
            .request_headers()
            .into_iter()
            .filter(|(path, _)| path == start_path)
            .collect();
        assert_eq!(
            start_requests.len(),
            2,
            "expected run_start + run_from_chat on {start_path}"
        );
        assert_eq!(start_headers.len(), 2);
        for (idx, ((_, body), (_, headers))) in
            start_requests.iter().zip(start_headers.iter()).enumerate()
        {
            assert!(
                body.get("protocol_version").is_none() && body.get("capabilities").is_none(),
                "plain start #{idx} on {start_path} keeps v1-compatible start body: {body}"
            );
            assert_eq!(
                headers.get(PROTOCOL_VERSION_HEADER).map(String::as_str),
                Some(PROTOCOL_VERSION_V2),
                "plain start #{idx} on {start_path} negotiates v2 via header"
            );
            assert_eq!(
                headers.get(CLIENT_CAPABILITIES_HEADER).map(String::as_str),
                Some(HEADER_CLIENT_CAPABILITIES),
                "plain start #{idx} on {start_path} must advertise optional_max_turns and reads_stages on wire"
            );
        }
    }
}

#[tokio::test]
async fn requirements_debug_and_coding_declare_reads_stages_in_header_and_body() {
    use tamma_brain_client::protocol::{
        RunContext, RunOrigin, CAPABILITY_READS_STAGES, CLIENT_CAPABILITIES_HEADER,
    };

    let s = seat("pro", Engine::Full).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    let ctx = RunContext {
        device_id: "dev-1".into(),
        thread_id: "thr-1".into(),
        project_id: Some("proj-1".into()),
        request_id: Some("req-1".into()),
        origin: RunOrigin::Chat,
    };

    s.svc
        .requirements_start(ctx.clone(), "req-cap-hdr-1")
        .await
        .unwrap();
    for wf_id in [
        tamma_brain_client::devruns::DESKTOP_DEBUG_WORKFLOW_ID,
        tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID,
    ] {
        // MockBrain records every authenticated start request before checking playbooks.
        let _ = s
            .svc
            .devrun_start(wf_id, ctx.clone(), &[], &format!("dev-cap-hdr-{wf_id}"))
            .await;
    }

    let start_bodies: Vec<_> = s
        .mock
        .requests()
        .into_iter()
        .filter(|(path, _)| path == "/v1/workflows/start")
        .collect();
    let start_headers: Vec<_> = s
        .mock
        .request_headers()
        .into_iter()
        .filter(|(path, _)| path == "/v1/workflows/start")
        .collect();
    assert_eq!(
        start_bodies.len(),
        3,
        "expected requirements + debug + coding starts"
    );
    assert_eq!(start_headers.len(), 3);
    for (idx, ((_, body), (_, headers))) in
        start_bodies.iter().zip(start_headers.iter()).enumerate()
    {
        // Requirements, debug and coding steps each read the earlier stages they name.
        let body_caps = body["capabilities"]
            .as_array()
            .expect("specialized start declares capabilities");
        assert!(
            body_caps
                .iter()
                .any(|c| c.as_str() == Some(CAPABILITY_READS_STAGES)),
            "specialized start #{idx} reads_stages in body: {body}"
        );
        let caps_hdr = headers
            .get(CLIENT_CAPABILITIES_HEADER)
            .map(String::as_str)
            .unwrap_or_default();
        assert!(
            caps_hdr
                .split(',')
                .any(|c| c.trim() == CAPABILITY_READS_STAGES),
            "specialized start #{idx} reads_stages in header: {caps_hdr}"
        );
    }
}

/// The gateway's latest reply says what it supports, a refusal too; a requirements start (and no
/// other) declares `requirements_settled_by`, in the body and in the header.
#[tokio::test]
async fn the_gateways_latest_reply_says_what_it_supports_and_requirements_declare_settled_by() {
    use tamma_brain_client::protocol::{
        ErrorCode, RunContext, RunOrigin, CAPABILITY_REQUIREMENTS_SETTLED_BY as SETTLED_BY,
        CLIENT_CAPABILITIES_HEADER,
    };

    let s = seat("pro", Engine::Full).await;
    assert!(!s.svc.gateway_supports(SETTLED_BY), "no reply yet");
    s.mock
        .set_gateway_capabilities(Some("other, requirements_settled_by"));
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    assert!(
        !s.svc.gateway_supports(SETTLED_BY),
        "a device call says nothing"
    );
    // The workflow list is under the same path, and so are its `304` and its `404`.
    for (gone, status) in [(false, 200), (false, 304), (true, 404)] {
        s.mock.set_gateway_capabilities(None);
        let _ = s.svc.requirements_cancel("t").await;
        assert!(!s.svc.gateway_supports(SETTLED_BY));
        s.mock.set_catalog_not_found(gone);
        s.mock
            .set_gateway_capabilities(Some("other, requirements_settled_by"));
        let _ = s.svc.workflow_catalog().await;
        assert_eq!(s.mock.seen().last().unwrap().status, status);
        assert!(s.svc.gateway_supports(SETTLED_BY), "{status}");
    }
    assert!(!s.svc.gateway_supports("refusal_tool_hash"));

    let ctx = RunContext {
        device_id: "dev-1".into(),
        thread_id: "thr-1".into(),
        project_id: None,
        request_id: None,
        origin: RunOrigin::Chat,
    };
    // Rolled back while the run goes on.
    s.mock.set_gateway_capabilities(None);
    s.svc
        .requirements_start(ctx.clone(), "req-settled-1")
        .await
        .unwrap();
    assert!(!s.svc.gateway_supports(SETTLED_BY), "no header");
    s.mock.set_gateway_capabilities(Some(SETTLED_BY));
    s.mock
        .inject("/v1/workflows/start", 400, ErrorCode::BadRequest);
    let coding = tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID;
    s.svc
        .devrun_start(coding, ctx.clone(), &[], "dev-settled-1")
        .await
        .unwrap_err();
    assert!(s.svc.gateway_supports(SETTLED_BY), "a refusal counts too");
    // Recorded before the mock looks for a playbook, so its answer does not matter.
    let _ = s.svc.devrun_start(coding, ctx, &[], "dev-settled-2").await;

    let (mut starts, mut declared) = (0, 0);
    for ((path, body), (_, headers)) in s.mock.requests().iter().zip(s.mock.request_headers()) {
        if path != "/v1/workflows/start" {
            continue;
        }
        let requirements = body["workflow_id"] == "desktop-requirements";
        let in_body = body["capabilities"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c == SETTLED_BY));
        let in_header = headers
            .get(CLIENT_CAPABILITIES_HEADER)
            .is_some_and(|h| h.split(',').any(|c| c.trim() == SETTLED_BY));
        assert_eq!((in_body, in_header), (requirements, requirements), "{body}");
        starts += 1;
        declared += u32::from(requirements);
    }
    assert!(starts > 1, "a coding start was checked too");
    assert_eq!(declared, 1);
}

#[tokio::test]
async fn mock_brain_records_user_skipped_only_when_user_chooses_proceed() {
    use tamma_brain_client::protocol::{AnsweredBy, Decision, NextStepRequest};
    let s = seat("pro", Engine::Full).await;
    s.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();

    for (cid, answered_by, expected_reason) in [
        ("proceed-user", Some(AnsweredBy::User), "user_skipped"),
        (
            "proceed-auto",
            Some(AnsweredBy::Auto),
            "skipped_not_by_person",
        ),
        ("proceed-none", None, "skipped_not_by_person"),
    ] {
        let started = s.svc.requirements_start(context(), cid).await.unwrap();
        let assessed = s
            .svc
            .requirements_next_step(&NextStepRequest {
                run_token: started.run_token,
                step_seq: started.directive.step_seq,
                stage_id: started.directive.stage_id,
                receipt: serde_json::from_value(
                    json!({"status":"succeeded","requirements":{"verdict":"clarify"}}),
                )
                .unwrap(),
            })
            .await
            .unwrap();
        let Decision::Execute(ask) = assessed.decision else {
            panic!("ask step missing")
        };
        let asked = s
            .svc
            .requirements_next_step(&NextStepRequest {
                run_token: assessed.run_token,
                step_seq: ask.step_seq,
                stage_id: ask.stage_id,
                receipt: serde_json::from_value(json!({
                    "status":"succeeded",
                    "requirements":{"questions":[{"text":"Format?","options":["CSV","JSON"]}]}
                }))
                .unwrap(),
            })
            .await
            .unwrap();
        let Decision::AwaitHuman(ask_wait) = asked.decision else {
            panic!("ask wait missing")
        };
        let proceeded = s
            .svc
            .requirements_respond(
                &started.run_id,
                &asked.run_token,
                &ask_wait.wait_id,
                "proceed",
                answered_by,
            )
            .await
            .unwrap();
        let Decision::Execute(write) = proceeded.decision else {
            panic!("write step missing")
        };
        let doc = json!({"kind":"plan","sha256":"b".repeat(64),"byte_len":64});
        let written = s
            .svc
            .requirements_next_step(&NextStepRequest {
                run_token: proceeded.run_token,
                step_seq: write.step_seq,
                stage_id: write.stage_id,
                receipt: serde_json::from_value(json!({"status":"succeeded","documents":[doc]}))
                    .unwrap(),
            })
            .await
            .unwrap();
        let Decision::AwaitHuman(approve_wait) = written.decision else {
            panic!("approve wait missing")
        };
        assert_eq!(approve_wait.assumed, Some(true));
        assert_eq!(
            approve_wait.assumption_reason.as_deref(),
            Some(expected_reason),
            "cid={cid}"
        );
    }
}
