//! The v3 rollout gate read from the environment (D14-1), end to end: only
//! `TAMMA_BRAIN_FULL_V3=1` turns it on in `BrainConfig::for_state_root`, and a config read
//! that way makes a full-Brain start ask for v3 with `full_v3`.
//!
//! One test in its own binary: it sets process environment variables.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tamma_brain_client::driver::FULL_V3_ROLLOUT_ENV;
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{ExactCall, RunContext, RunOrigin};
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, Engine, ExactCallExecutor,
    RegisterParams, RetryPolicy, RunStartParams, SetSessionParams, StepContext,
};

const MARKER: &str = "SENTINEL-V3-ENV";

struct Quiet;

impl ExactCallExecutor for Quiet {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }
}

fn bearer() -> String {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    ["h.", claims.as_str(), ".s"].concat()
}

/// The start body a service built from the environment sends for a named workflow.
async fn start_body(root: &std::path::Path) -> serde_json::Value {
    std::fs::create_dir_all(root).unwrap();
    let fixture = bearer();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let mut cfg = BrainConfig::for_state_root(root);
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.event_poll = Duration::from_millis(20);
    let svc = BrainService::open(cfg, Arc::new(Quiet)).unwrap();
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
    let start: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "feature.v1",
        "issue": {"title": "Fix retry loop"},
        // Waited for, so no run is left going after the mock stops.
        "wait": true,
    }))
    .unwrap();
    let context = RunContext {
        device_id: "dev-1".into(),
        thread_id: "t-0123".into(),
        project_id: Some("p-1".into()),
        request_id: None,
        origin: RunOrigin::Chat,
    };
    svc.run_in_context(start, context, Arc::new(Quiet))
        .await
        .unwrap();
    mock.requests()
        .into_iter()
        .find(|(p, _)| p == "/v1/workflows/start")
        .expect("a start")
        .1
}

fn asks_v3(body: &serde_json::Value) -> bool {
    body["protocol_version"] == "v3"
        && body["capabilities"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c == "full_v3"))
}

#[tokio::test]
async fn only_tamma_brain_full_v3_1_turns_the_gate_on_end_to_end() {
    // Nothing else from the environment may point the service elsewhere.
    for k in ["TAMMA_BRAIN_URL", "TAMMA_AUTH_URL", "TAMMA_BORROWED_SEAT"] {
        std::env::remove_var(k);
    }
    let dir = tempfile::tempdir().unwrap();

    std::env::remove_var(FULL_V3_ROLLOUT_ENV);
    assert!(!BrainConfig::for_state_root(dir.path()).full_v3);
    for off in ["0", "true", "yes", " 1", "1 ", ""] {
        std::env::set_var(FULL_V3_ROLLOUT_ENV, off);
        assert!(!BrainConfig::for_state_root(dir.path()).full_v3, "{off:?}");
    }
    let body = start_body(&dir.path().join("off")).await;
    assert!(!asks_v3(&body), "{body}");
    assert_eq!(body["protocol_version"], "v2", "{body}");

    std::env::set_var(FULL_V3_ROLLOUT_ENV, "1");
    assert!(BrainConfig::for_state_root(dir.path()).full_v3);
    let body = start_body(&dir.path().join("on")).await;
    assert!(asks_v3(&body), "{body}");
    std::env::remove_var(FULL_V3_ROLLOUT_ENV);
}
