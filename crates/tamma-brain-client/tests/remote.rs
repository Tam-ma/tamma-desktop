//! Loopback integration suite for the Tamma AI Brain client: Free-mode zero network I/O, the
//! full paid flow (device registration → start → all four ExactCall kinds →
//! recursive sub-workflows with completion-proof fan-in → complete), disk forensics for the
//! compiled brief, and structured error handling.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{DocumentKind, ErrorCode, ExactCall};
use tamma_brain_client::{
    Artifact, BrainClientError, BrainConfig, BrainService, CallOutcome, CallStatus,
    ConfigureParams, ExactCallExecutor, RegisterParams, RetryPolicy, RevokeParams, RunEventsParams,
    RunIdParams, RunListParams, RunPendingParams, RunRespondParams, RunStartParams,
    SetSessionParams, StepContext,
};
use zeroize::Zeroizing;

const MARKER: &str = "SENTINEL-7f3c9a1e-BRIEF-IP";

/// Records which calls ran and echoes the brief into its artifacts (as a model might), so the
/// suite proves that even artifact bytes never reach the wire or the disk.
#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<String>>,
}

impl ExactCallExecutor for Recorder {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        self.calls.lock().unwrap().push(call.kind().to_owned());
        match call {
            ExactCall::ProviderTurn { .. } => CallOutcome {
                artifacts: vec![Artifact {
                    kind: DocumentKind::Plan,
                    bytes: Zeroizing::new(ctx.directive.compiled_brief.as_bytes().to_vec()),
                    summary: format!("provider output: {MARKER}"),
                }],
                ..Default::default()
            },
            ExactCall::VerifyGate { .. } => CallOutcome {
                note: Some(format!("command stderr: {MARKER}")),
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..Default::default()
            },
            ExactCall::GitAction { .. } => CallOutcome::default(),
            ExactCall::McpTool { .. } => CallOutcome {
                status: CallStatus::Succeeded,
                ..Default::default()
            },
            ExactCall::FileIssue(_) => CallOutcome::blocked("unsupported"),
            ExactCall::ProjectProbe { .. }
            | ExactCall::HygieneAction { .. }
            | ExactCall::DoneFacts { .. }
            | ExactCall::TrackerAction { .. } => CallOutcome::blocked("unsupported"),
        }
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

fn start_params(workflow: &str, wait: bool) -> RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": workflow,
        "issue": {"title": "Fix retry loop", "summary": "Backoff never resets", "labels": ["bug"], "language": "rust"},
        "wait": wait,
    }))
    .unwrap()
}

fn session(fixture: &str) -> SetSessionParams {
    serde_json::from_value(json!({"seat_jwt": fixture})).unwrap()
}

async fn paid(
    dir: &std::path::Path,
    mock: &MockBrain,
    fixture: &str,
    exec: Arc<Recorder>,
) -> BrainService {
    let svc = BrainService::open(config(dir), exec).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(session(fixture)).await.unwrap();
    svc.register_device(RegisterParams {
        label: Some("CI laptop".into()),
    })
    .await
    .unwrap();
    svc
}

#[tokio::test]
async fn free_mode_makes_zero_network_requests() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path()), Arc::new(Recorder::default())).unwrap();
    // The URL points at the mock, the user is signed in — but Tamma AI is OFF.
    svc.configure(ConfigureParams {
        tamma_ai_enabled: None,
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.set_session(
        serde_json::from_value(json!({"seat_jwt": fixture, "auto_register_device": true})).unwrap(),
    )
    .await
    .unwrap();
    let status = svc.status().unwrap();
    assert_eq!(status["mode"], "free_basic_local");
    assert_eq!(status["tamma_ai_enabled"], false);

    let e = svc
        .run_start(start_params("feature.v1", true))
        .await
        .unwrap_err();
    assert_eq!(e, BrainClientError::TammaAiDisabled);
    assert_eq!(e.stable_code(), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    assert_eq!(e.code(), Some(ErrorCode::EntitlementTammaAiRequired));
    let e = svc
        .register_device(RegisterParams::default())
        .await
        .unwrap_err();
    assert_eq!(e.stable_code(), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    let e = svc
        .revoke_device(RevokeParams::default())
        .await
        .unwrap_err();
    assert_eq!(e.stable_code(), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        mock.request_count(),
        0,
        "Free mode must not reach the Brain"
    );
}

#[tokio::test]
async fn paid_mode_runs_exact_calls_and_recursive_sub_workflows() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(Recorder::default());
    let original = Arc::new(Recorder::default());
    let svc = paid(dir.path(), &mock, &fixture, original.clone()).await;
    svc.set_executor(exec.clone());
    let st = svc.status().unwrap();
    assert_eq!(st["mode"], "paid_tamma_ai");
    assert_eq!(st["device_registered"], true);
    assert_eq!(
        st["seat_tier"], "pro",
        "unverified display tier from the claim"
    );

    let v = svc
        .run_start(start_params("feature.v1", true))
        .await
        .unwrap();
    assert!(original.calls.lock().unwrap().is_empty());
    assert_eq!(v["status"], "completed", "{v}");
    assert_eq!(v["outcome"], "completed");
    assert_eq!(v["depth"], 0);
    assert_eq!(v["children"].as_array().unwrap().len(), 2);
    assert_eq!(v["children_completed"], 2);
    for c in v["children"].as_array().unwrap() {
        assert_eq!(c["depth"], 1);
        assert_eq!(c["parent_run_id"], v["run_id"]);
        assert_eq!(c["status"], "completed");
    }
    assert!(v.get("run_token").is_none());
    assert!(
        mock.fan_in_verified(),
        "children's completion proofs reached the parent"
    );

    let kinds = exec.calls.lock().unwrap().clone();
    for k in ["provider_turn", "verify_gate", "git_action", "mcp_tool"] {
        assert!(kinds.iter().any(|x| x == k), "{k} not executed: {kinds:?}");
    }
    assert_eq!(
        kinds.iter().filter(|k| *k == "provider_turn").count(),
        3,
        "parent + 2 children"
    );
    assert_eq!(mock.orc_calls(), 0);
    assert!(mock.seen().iter().all(|s| !s.path.contains("orc/decide")));
    assert_eq!(mock.count("/v1/devices/register"), 1);
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    // 1 parent step + 2 child steps + 1 fan-in.
    assert_eq!(mock.count("/v1/workflows/next-step"), 4);

    // Receipts are compact: digests and flags, never the brief or artifact bytes.
    for body in mock.request_bodies() {
        assert!(!body.to_string().contains(MARKER), "executor text escaped");
        assert!(body.get("providers").is_none());
        assert!(body.get("previous_provider").is_none());
        assert!(body.get("budget").is_none());
        assert!(body["issue"].get("language").is_none());
    }
    let first = &mock.receipts()[0];
    assert_eq!(first["status"], "succeeded");
    assert_eq!(first["tests_passed"], true);
    assert_eq!(first["documents"][0]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        mock.receipts()[3]["child_summaries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let listed = svc.run_list(RunListParams::default()).unwrap();
    assert_eq!(listed["count"], 3);
    let kids = svc
        .run_list(RunListParams {
            limit: None,
            parent_run_id: v["run_id"].as_str().map(str::to_owned),
        })
        .unwrap();
    assert_eq!(kids["count"], 2);
}

/// Runs each call; a verify gate says Tamma is stopping (the machine-load gate closed, #966).
struct Stopping;

impl ExactCallExecutor for Stopping {
    fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        match call {
            ExactCall::VerifyGate { .. } => CallOutcome::failed(tamma_brain_client::STOPPING),
            _ => CallOutcome::default(),
        }
    }
}

/// Runs the parent's calls; every call of a sub-workflow says Tamma is stopping.
struct StoppingInChildren;

impl ExactCallExecutor for StoppingInChildren {
    fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        if ctx.depth > 0 {
            CallOutcome::failed(tamma_brain_client::STOPPING)
        } else {
            CallOutcome::default()
        }
    }
}

/// The STOPPING ruling: a sub-workflow Tamma stopping turned away leaves its parent
/// `interrupted` too, with no fan-in sent; no run reads as a person's cancel.
#[tokio::test]
async fn a_sub_workflow_tamma_stopping_turned_away_leaves_its_parent_interrupted() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    svc.set_executor(Arc::new(StoppingInChildren));
    let _ = svc.run_start(start_params("feature.v1", true)).await;
    let listed = svc.run_list(RunListParams::default()).unwrap();
    let runs = listed["runs"].as_array().unwrap();
    let parent = runs.iter().find(|r| r["depth"] == 0).unwrap();
    assert_eq!(parent["status"], "interrupted", "{listed}");
    assert!(runs.iter().all(|r| r["status"] != "cancelled"), "{listed}");
    assert!(
        mock.receipts()
            .iter()
            .all(|r| r.get("child_summaries").is_none()),
        "a fan-in was sent: {:?}",
        mock.receipts()
    );
    svc.shutdown(Duration::from_secs(1)).await;
}

/// #966 review, item 5, and the STOPPING ruling: a check that did not run because Tamma is
/// stopping is no failed step and no person's cancel: no receipt reaches the Brain, and the
/// run is left `interrupted`, as a hard stop leaves it.
#[tokio::test]
async fn a_call_that_did_not_run_because_tamma_is_stopping_sends_no_receipt() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    svc.set_executor(Arc::new(Stopping));
    let _ = svc.run_start(start_params("feature.v1", true)).await;
    assert!(mock.receipts().is_empty(), "{:?}", mock.receipts());
    let listed = svc.run_list(RunListParams::default()).unwrap();
    assert_eq!(listed["runs"][0]["status"], "interrupted", "{listed}");
    assert_eq!(
        listed["runs"][0]["last_error_code"], "BRAIN.STOPPING",
        "{listed}"
    );
    svc.shutdown(Duration::from_secs(1)).await;
}

/// Disk forensics: the compiled brief (and everything else from the directive) never lands in
/// `TAMMA_HOME/brain`, raw bytes included (DB, WAL, SHM, device and session files).
#[tokio::test]
async fn compiled_brief_never_touches_disk() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let v = svc
        .run_start(start_params("feature.v1", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "completed");
    let rendered = v.to_string();
    assert!(!rendered.contains(MARKER));
    assert!(!rendered.contains("compiled_brief"));

    let brain_dir = dir.path().join("brain");
    let mut scanned = 0;
    for entry in std::fs::read_dir(&brain_dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        scanned += 1;
        let hits = bytes
            .windows(MARKER.len())
            .filter(|w| *w == MARKER.as_bytes())
            .count();
        assert_eq!(hits, 0, "sentinel found in {}", path.display());
    }
    assert!(scanned >= 3, "db, device files and session were scanned");
    drop(svc);
    // Every text cell of every table, after the WAL is checkpointed.
    let conn = rusqlite::Connection::open(brain_dir.join("brain.sqlite")).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for t in tables {
        let mut st = conn.prepare(&format!("SELECT * FROM {t}")).unwrap();
        let cols = st.column_count();
        let mut rows = st.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..cols {
                if let Ok(Some(s)) = row.get::<_, Option<String>>(i) {
                    assert!(!s.contains(MARKER), "{t}");
                    assert!(!s.contains("Confidential brief"), "{t}");
                }
            }
        }
    }
    let bytes = std::fs::read(brain_dir.join("brain.sqlite")).unwrap();
    assert_eq!(
        bytes
            .windows(MARKER.len())
            .filter(|w| *w == MARKER.as_bytes())
            .count(),
        0
    );
}

#[tokio::test]
async fn structured_brain_errors_map_to_run_states() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;

    // 403: the seat is not entitled (server-side), surfaced verbatim.
    mock.inject(
        "/v1/workflows/start",
        403,
        ErrorCode::EntitlementTammaAiRequired,
    );
    let e = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap_err();
    assert_eq!(e.stable_code(), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    assert_eq!(e.http_status(), Some(403));

    // Held-back workflow: refused on start with WORKFLOW.NOT_AVAILABLE, never falls back.
    let starts_before = mock
        .requests()
        .iter()
        .filter(|(p, _)| p == "/v1/workflows/start")
        .count();
    mock.inject("/v1/workflows/start", 409, ErrorCode::WorkflowNotAvailable);
    let e = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap_err();
    assert_eq!(e.stable_code(), "WORKFLOW.NOT_AVAILABLE");
    assert_eq!(e.http_status(), Some(409));
    assert_eq!(e.code(), Some(ErrorCode::WorkflowNotAvailable));
    assert!(!e.is_transient());
    // MockBrain returns the injected error before recording in `requests()`, so a fallback
    // retry or second workflow start would have incremented `starts_after`.
    let starts_after = mock
        .requests()
        .iter()
        .filter(|(p, _)| p == "/v1/workflows/start")
        .count();
    assert_eq!(
        starts_after, starts_before,
        "held-back workflow must fail without falling back to another flow"
    );

    // 410: the pinned workflow version was retired mid-run.
    mock.inject(
        "/v1/workflows/next-step",
        410,
        ErrorCode::WorkflowVersionRetired,
    );
    let v = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "retired");
    assert_eq!(v["last_error_code"], "WORKFLOW.VERSION_RETIRED");

    // 503: the cell stays unavailable through every retry → suspended (resumable later).
    for _ in 0..3 {
        mock.inject("/v1/workflows/next-step", 503, ErrorCode::CellUnavailable);
    }
    let v = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "suspended");
    assert_eq!(v["last_error_code"], "CELL.UNAVAILABLE");

    // One transient 503 is retried transparently.
    mock.inject("/v1/workflows/next-step", 503, ErrorCode::CellUnavailable);
    let v = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "completed");

    // Revoking this device makes every later call 401.
    let r = svc.revoke_device(RevokeParams::default()).await.unwrap();
    assert_eq!(r["revoked"], true);
    assert_eq!(r["this_device"], true);
    assert_eq!(svc.status().unwrap()["device_registered"], false);
    let e = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap_err();
    assert_eq!(e.stable_code(), "BRAIN.DEVICE_NOT_REGISTERED");
    let e = svc
        .register_device(RegisterParams::default())
        .await
        .unwrap_err();
    assert_eq!(
        e.http_status(),
        Some(403),
        "a revoked device can never re-register"
    );
    // Even with local state forced back, the Brain rejects the revoked key with 401.
    svc.store().set_device_registered(true).unwrap();
    let e = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap_err();
    assert!(e.is_unauthorized(), "{e:?}");
    assert_eq!(e.stable_code(), "BRAIN.UNAUTHORIZED");
}

#[tokio::test]
async fn cancellation_and_status_lookups() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let e = svc
        .run_status(RunIdParams {
            run_id: "missing".into(),
        })
        .unwrap_err();
    assert_eq!(e.stable_code(), "BRAIN.NOT_FOUND");
    let v = svc
        .run_start(start_params("simple.v1", true))
        .await
        .unwrap();
    let c = svc
        .run_cancel(RunIdParams {
            run_id: v["run_id"].as_str().unwrap().into(),
        })
        .unwrap();
    assert_eq!(c["cancelled"], false, "terminal runs are not cancelled");
    // Disabling Tamma AI returns to Free mode immediately.
    let st = svc
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(false),
            brain_url: None,
            engine: None,
        })
        .unwrap();
    assert_eq!(st["mode"], "free_basic_local");
    let before = mock.request_count();
    assert!(svc
        .run_start(start_params("simple.v1", true))
        .await
        .is_err());
    assert_eq!(mock.request_count(), before);
    svc.shutdown(Duration::from_secs(1)).await;
}

#[test]
fn run_start_rejects_custom_workflow_fields() {
    for extra in ["definition", "graph", "steps", "workflow_yaml", "brief"] {
        let mut v = json!({"workflow_id": "feature.v1", "issue": {"title": "t"}});
        v[extra] = json!("anything");
        assert!(
            serde_json::from_value::<RunStartParams>(v).is_err(),
            "{extra}"
        );
    }
    let nested = json!({"workflow_id": "feature.v1", "issue": {"title": "t", "steps": []}});
    assert!(serde_json::from_value::<RunStartParams>(nested).is_err());
    let unknown = json!({"tamma_ai_enabled": true, "bogus": 1});
    assert!(serde_json::from_value::<ConfigureParams>(unknown).is_err());
}

#[test]
fn urls_are_validated_on_configure() {
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path()), Arc::new(Recorder::default())).unwrap();
    for bad in [
        "http://brain.example.com",
        "ftp://x",
        "https://u:p@x.dev",
        "https://x.dev/path",
    ] {
        let e = svc
            .configure(ConfigureParams {
                tamma_ai_enabled: None,
                brain_url: Some(bad.into()),
                engine: None,
            })
            .unwrap_err();
        assert_eq!(e.stable_code(), "BRAIN.INVALID_URL", "{bad}");
    }
    let st = svc
        .configure(ConfigureParams {
            tamma_ai_enabled: None,
            brain_url: Some("http://[::1]:8443".into()),
            engine: None,
        })
        .unwrap();
    assert_eq!(st["brain_url"], "http://[::1]:8443");
    // Status never carries credentials or private material.
    let shown = st.to_string();
    for banned in ["seat_jwt", "private", "device.key"] {
        assert!(!shown.contains(banned), "{banned}");
    }
}

#[tokio::test]
async fn repointing_the_brain_url_signs_out_and_never_forwards_the_session() {
    let fixture = "h.e30.s";
    let trusted = MockBrain::start(fixture, MARKER).await.unwrap();
    // A second origin that would accept the same seat value if it were ever offered.
    let other = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &trusted, fixture, Arc::new(Recorder::default())).await;
    assert_eq!(svc.status().unwrap()["signed_in"], true);

    svc.configure(ConfigureParams {
        tamma_ai_enabled: None,
        brain_url: Some(other.url()),
        engine: None,
    })
    .unwrap();
    let st = svc.status().unwrap();
    assert_eq!(st["signed_in"], false);
    assert_eq!(st["device_registered"], false);
    let err = svc
        .run_start(start_params("feature.v1", false))
        .await
        .unwrap_err();
    assert_eq!(err.stable_code(), "BRAIN.NOT_SIGNED_IN");
    assert!(svc
        .register_device(RegisterParams::default())
        .await
        .is_err());
    assert_eq!(
        other.request_count(),
        0,
        "no request reached the new origin"
    );

    // Re-pointing back does not resurrect the old session either.
    svc.configure(ConfigureParams {
        tamma_ai_enabled: None,
        brain_url: Some(trusted.url()),
        engine: None,
    })
    .unwrap();
    assert_eq!(svc.status().unwrap()["signed_in"], false);
    trusted.stop();
    other.stop();
}

#[test]
fn a_session_bound_to_one_origin_is_invisible_to_another() {
    let dir = tempfile::tempdir().unwrap();
    let store = tamma_brain_client::SessionStore::new(
        dir.path(),
        tamma_brain_client::MemorySeatVault::for_dir(dir.path()),
    );
    store.save("https://brain.example.test", "a.b.c").unwrap();
    assert!(store.load("https://brain.example.test").unwrap().is_some());
    assert!(store.load("http://127.0.0.1:9").unwrap().is_none());
}

#[tokio::test]
async fn chat_consent_is_persistent_and_precedes_the_first_workflow_request() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(Recorder::default());
    let cfg = config(dir.path());
    let service = BrainService::open(cfg.clone(), exec.clone()).unwrap();
    service
        .configure(ConfigureParams {
            brain_url: Some(mock.url()),
            engine: None,
            tamma_ai_enabled: Some(true),
        })
        .unwrap();
    let mut login = session(fixture);
    login.auto_register_device = Some(true);
    service.set_session(login).await.unwrap();
    assert_eq!(mock.request_count(), 0, "automatic device registration");
    assert!(service
        .register_device(RegisterParams::default())
        .await
        .is_err());
    // Simulate a device registered before consent was introduced.
    service.store().set_device_registered(true).unwrap();
    assert!(service
        .run_start(start_params("feature.v1", true))
        .await
        .is_err());
    assert!(service
        .run_from_chat(start_params("bugfix-fast", true), exec.clone())
        .await
        .is_err());
    assert!(service
        .revoke_device(RevokeParams::default())
        .await
        .is_err());
    assert_eq!(mock.request_count(), 0);
    service.accept_workflow_consent().unwrap();
    service
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    drop(service);
    let service = BrainService::open(config(dir.path()), exec.clone()).unwrap();
    assert_eq!(service.status().unwrap()["workflow_consent"], true);
    service
        .run_from_chat(start_params("bugfix-fast", true), exec)
        .await
        .unwrap();
    assert_eq!(mock.count("/v1/workflows/start"), 1);
}

/// Regression: provider turns are routed locally and never contact `/v1/orc/decide`.
#[tokio::test]
async fn provider_turns_never_call_orc_decide() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockBrain::start("h.e30.s", MARKER).await.unwrap();
    let exec = Arc::new(Recorder::default());
    let svc = paid(dir.path(), &mock, "h.e30.s", exec.clone()).await;

    let single = svc
        .run_start(start_params("provider_turn.v1", true))
        .await
        .unwrap();
    assert_eq!(single["status"], "completed");

    let repeated = svc
        .run_start(start_params("repeat-provider.v1", true))
        .await
        .unwrap();
    assert_eq!(repeated["status"], "completed");

    assert_eq!(
        exec.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|k| *k == "provider_turn")
            .count(),
        4,
        "1 restricted turn + 3 repeated default turns"
    );
    assert_eq!(mock.orc_calls(), 0);
    assert_eq!(mock.count("/v1/orc/decide"), 0);
    for req in mock.seen() {
        assert!(
            !req.path.contains("orc/decide"),
            "unexpected orc/decide request: {req:?}"
        );
        assert!(
            matches!(
                req.path.as_str(),
                "/v1/devices/register" | "/v1/workflows/start" | "/v1/workflows/next-step"
            ),
            "unexpected Brain route during provider turns: {req:?}"
        );
    }
    let bodies = mock.request_bodies();
    for body in &bodies {
        assert!(
            body.get("providers").is_none(),
            "unexpected providers: {body}"
        );
        assert!(
            body.get("previous_provider").is_none(),
            "unexpected previous_provider: {body}"
        );
    }
    assert!(!serde_json::to_string(&bodies).unwrap().contains(MARKER));
}

#[tokio::test]
async fn every_endpoint_checks_consent_and_evaluation_receipts_are_sanitized_on_the_wire() {
    use tamma_brain_client::{
        client::{build_http, RemoteWorkflowBrain},
        device::DeviceIdentity,
        protocol::*,
        store::BrainStore,
    };
    let dir = tempfile::tempdir().unwrap();
    let mock = MockBrain::start("h.e30.s", MARKER).await.unwrap();
    let store = Arc::new(BrainStore::open(dir.path()).unwrap());
    let device = Arc::new(
        DeviceIdentity::load_or_create(
            dir.path(),
            &*tamma_brain_client::MemorySeatVault::for_dir(dir.path()),
        )
        .unwrap(),
    );
    let client = RemoteWorkflowBrain::new(
        build_http(&Default::default()).unwrap(),
        mock.url(),
        device,
        Some(Zeroizing::new("h.e30.s".into())),
        store.clone(),
    );
    let req:EvaluateRequest=serde_json::from_value(json!({"run_token":"test","kind":"gate","autonomy":"guided","issue":{"title":"request","language":MARKER},"receipt":{"status":"blocked","notes":MARKER,"documents":[{"kind":"plan","sha256":"a".repeat(64),"byte_len":1,"summary":MARKER}],"child_summaries":[{"child_run_id":"child","outcome":"completed","completion_proof":"proof","summary":MARKER}]}})).unwrap();
    let next = NextStepRequest {
        run_token: "test".into(),
        step_seq: 1,
        stage_id: "test".into(),
        receipt: req.receipt.clone().unwrap(),
    };
    assert!(client.healthz().await.is_err());
    assert!(client.register_device(None, None).await.is_err());
    assert!(client.revoke_device("device").await.is_err());
    assert!(client.next_step(&next).await.is_err());
    assert!(client.evaluate(&req).await.is_err());
    assert_eq!(mock.request_count(), 0);
    store.accept_workflow_consent().unwrap();
    client.register_device(None, None).await.unwrap();
    client.evaluate(&req).await.unwrap();
    assert_eq!(mock.count("/v1/workflows/evaluate"), 1);
    let bodies = mock.request_bodies();
    assert_eq!(
        bodies[1]["receipt"]["child_summaries"][0]["child_run_id"],
        "child"
    );
    assert!(!serde_json::to_string(&bodies).unwrap().contains(MARKER));
}

/// Starts one run with the given issue and returns the `issue` object the mock Tamma AI server
/// received, plus every request body it saw.
async fn sent_issue(title: &str, summary: &str, labels: &[String]) -> (serde_json::Value, String) {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockBrain::start("h.e30.s", MARKER).await.unwrap();
    let svc = paid(dir.path(), &mock, "h.e30.s", Arc::new(Recorder::default())).await;
    let params: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "feature.v1",
        "issue": {"title": title, "summary": summary, "labels": labels},
        "wait": true,
    }))
    .unwrap();
    let run = svc.run_start(params).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    let bodies = mock.request_bodies();
    let issue = bodies
        .iter()
        .find_map(|b| b.get("issue").cloned())
        .expect("start request");
    // Random key material (the device public key and run tokens) is random text and can spell a short
    // name like "Jr" by chance, so it is blanked before the leak checks scan the wire text.
    let mut bodies = serde_json::Value::Array(bodies);
    blank_random_fields(&mut bodies);
    (issue, serde_json::to_string(&bodies).unwrap())
}

fn blank_random_fields(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                // Exact names only, so a future user-text field can never be blanked by accident.
                if val.is_string() && matches!(k.as_str(), "public_key" | "run_token") {
                    *val = serde_json::Value::String(String::new());
                } else {
                    blank_random_fields(val);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(blank_random_fields),
        _ => {}
    }
}

/// Key- and path-shaped values are assembled at runtime so the source holds neither.
fn fake_key() -> String {
    format!(
        "{}{}",
        ["sk", "ant", "api03"].join("-"),
        "-Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9"
    )
}

fn mac_users() -> String {
    ["", "Users", ""].join("/")
}

/// User names that broke earlier shape rules: lower case, particles, initials, apostrophes,
/// four words, Arabic and Japanese (written as escapes so the source stays ASCII).
fn leak_names() -> Vec<String> {
    vec![
        "john doe".into(),
        "Mary van der Berg".into(),
        "Dr. Smith".into(),
        "John A. Doe".into(),
        "Maria De La Cruz".into(),
        "O'Brien".into(),
        "Pat O'Brien".into(),
        "\u{645}\u{62d}\u{645}\u{62f} \u{62f}\u{631}\u{648}\u{64a}\u{634}".into(),
        "\u{5c71}\u{7530} \u{592a}\u{90ce}".into(),
    ]
}

/// Regression: a typed request reaches Tamma AI without pasted credentials or the computer's
/// user name (home folders become `~`), whichever caller built it.
#[tokio::test]
async fn the_request_sent_never_carries_credentials_or_home_folders() {
    let user = "privacyprobeuser";
    let mac_home = format!("{}{user}", mac_users());
    let win_home = ["D:", "Users", user].join("\\");
    let key = fake_key();
    let (issue, wire) = sent_issue(
        &format!("Fix {mac_home}/acme/src/lib.rs"),
        &format!("Fails in {win_home}\\acme\\main.rs with key {key}"),
        &[format!("{mac_home}/x")],
    )
    .await;
    assert_eq!(issue["title"], "Fix ~/acme/src/lib.rs");
    assert_eq!(
        issue["summary"],
        "Fails in ~\\acme\\main.rs with key [REDACTED]"
    );
    assert_eq!(issue["labels"], json!(["~/x"]));
    assert!(!wire.contains(user), "{wire}");
    assert!(!wire.contains(&key), "{wire}");
}

/// Regression: chat and scheduled runs cut one typed request into a title (first 256
/// characters) and a summary. A key or a home folder straddling that cut must still be removed.
#[tokio::test]
async fn a_key_or_home_folder_straddling_the_title_cut_never_reaches_the_wire() {
    let key = fake_key();
    let home = format!("{}straddleprobe/acme", mac_users());
    // Assembled at runtime so no key-shaped literal sits in the source.
    let pem = [
        ["-----BEGIN", "PRIVATE", "KEY-----"].join(" "),
        "UEVNcHJvYmVQRU1wcm9iZQ".to_owned(),
        ["-----END", "PRIVATE", "KEY-----"].join(" "),
    ]
    .join("\n");
    let jwt = [
        "eyJhbGciOiJub25lIn0",
        "cGF5bG9hZHByb2Jl",
        "c2lnbmF0dXJlcHJvYmU",
    ]
    .join(".");
    for (lead, secret, needle) in [
        (245, key.as_str(), "Zq9Zq9"),
        (252, key.as_str(), "Zq9Zq9"),
        (250, home.as_str(), "straddleprobe"),
        (230, pem.as_str(), "UEVNcHJvYmVQRU1wcm9iZQ"),
        (215, pem.as_str(), "UEVNcHJvYmVQRU1wcm9iZQ"),
        (220, jwt.as_str(), "cGF5bG9hZHByb2Jl"),
        (240, jwt.as_str(), "c2lnbmF0dXJlcHJvYmU"),
    ] {
        let request = format!("{} {secret} and more", "a".repeat(lead));
        let (title, summary) = tamma_brain_client::scrub::split_request(&request);
        let (issue, wire) = sent_issue(&title, &summary, &[]).await;
        assert!(!wire.contains(needle), "lead {lead}: {wire}");
        let sent = [
            issue["title"].as_str().unwrap(),
            issue["summary"].as_str().unwrap(),
        ]
        .concat();
        // Each field is trimmed, so a space at the cut may go; the words after the secret stay.
        assert!(sent.replace(' ', "").ends_with("andmore"), "{sent}");
    }
}

/// Regression: every way a Windows, Linux or macOS home folder is pasted loses its user name on
/// the wire, including this computer's own home folder (`USERPROFILE` / `HOME`), while routes,
/// web addresses and kebab-case names stay exactly as typed.
#[tokio::test]
async fn home_folders_in_every_form_are_removed_and_ordinary_text_is_kept() {
    let u = mac_users();
    let cases: Vec<(String, String)> = vec![
        (
            ["C:", "Users", "John Doe", "proj", "a.rs"].join("\\"),
            "~\\proj\\a.rs".into(),
        ),
        (["c:", "users", "alice", "proj"].join("/"), "~/proj".into()),
        (
            ["C:", "Users", "alice", "proj"].join("\\\\"),
            "~\\\\proj".into(),
        ),
        (format!("/c{u}alice/proj"), "~/proj".into()),
        (format!("/mnt/c{u}alice/proj"), "~/proj".into()),
        ("/home/carol/w/x.py".into(), "~/w/x.py".into()),
        // Git Bash and WSL in lower case, and with a name that has a space.
        (
            ["", "c", "users", "frank", "proj"].join("/"),
            "~/proj".into(),
        ),
        (
            ["", "mnt", "c", "users", "frank", "proj"].join("/"),
            "~/proj".into(),
        ),
        (
            ["", "c", "Users", "Grace Hopper", "proj"].join("/"),
            "~/proj".into(),
        ),
        // Extended-length paths, plain and JSON-escaped, and file:/// addresses.
        (
            format!(
                r"\\?\{}",
                ["C:", "Users", "frank", "proj", "main.rs"].join("\\")
            ),
            r"\\?\~\proj\main.rs".into(),
        ),
        (
            format!(r"\\\\?\\{}", ["C:", "Users", "frank", "x"].join("\\\\")),
            r"\\\\?\\~\\x".into(),
        ),
        (
            format!("file:///{}", ["c:", "users", "frank", "x"].join("/")),
            "file:///~/x".into(),
        ),
        (
            format!("file:///{}", ["C:", "Users", "Grace Hopper", "x"].join("/")),
            "file:///~/x".into(),
        ),
        // A name with a space, followed by punctuation or a line break.
        (["C:", "Users", "Grace Hopper."].join("\\"), "~.".into()),
        // A comma may be part of a Windows name, so it goes with it.
        (["C:", "Users", "Grace Hopper,"].join("\\"), "~".into()),
        (
            ["C:", "Users", "Grace Hopper\nnext"].join("\\"),
            "~\nnext".into(),
        ),
        (
            [&["C:", "Users", "frank"].join("\\"), " and foo/bar"].concat(),
            // Over-redaction is preferred to leaking part of a name.
            "~/bar".into(),
        ),
        ("cd /home/erin".into(), "cd ~".into()),
        (
            "scp build:/home/erin/out.log".into(),
            "scp build:~/out.log".into(),
        ),
        // A random key whose body holds a dash is still a key.
        (
            ["sk", "Ab3x", "9KqZ_t7Lm2Np4Rs"].join("-"),
            "[REDACTED]".into(),
        ),
        (format!("{u}dave/src"), "~/src".into()),
        ("GET /users/me".into(), "GET /users/me".into()),
        ("/users/123/orders".into(), "/users/123/orders".into()),
        ("/home/hero.tsx".into(), "/home/hero.tsx".into()),
        (
            "https://example.test/Users/guide".into(),
            "https://example.test/Users/guide".into(),
        ),
        (
            "sk-adapter-cloudflare".into(),
            "sk-adapter-cloudflare".into(),
        ),
        ("sk-loading-skeleton.".into(), "sk-loading-skeleton.".into()),
    ];
    // Names that broke earlier shape rules, in every Windows spelling (round-3 review).
    let mut cases = cases;
    for name in leak_names() {
        for (path, want) in [
            (["C:", "Users", &name, "proj"].join("\\"), "~\\proj"),
            (["", "c", "users", &name, "proj"].join("/"), "~/proj"),
            (["", "mnt", "c", "users", &name, "proj"].join("/"), "~/proj"),
            (
                format!(r"\\?\{}", ["C:", "Users", &name, "proj"].join("\\")),
                r"\\?\~\proj",
            ),
            (
                format!("FILE:///{}", ["c:", "users", &name, "proj"].join("/")),
                "FILE:///~/proj",
            ),
        ] {
            cases.push((path, want.into()));
        }
        cases.push((
            format!("{}.", ["C:", "Users", &name].join("\\")),
            "~.".into(),
        ));
    }
    cases.extend([
        (format!("{u}O'Brien/proj"), "~/proj".into()),
        ("/home/o'brien/proj".into(), "~/proj".into()),
        (format!("File://{u}frank/x"), "File://~/x".into()),
        (format!("file://localhost{u}frank/x"), "file:~/x".into()),
        (
            format!(
                "cannot open {}: Permission denied",
                ["C:", "Users", "Grace Hopper"].join("\\")
            ),
            "cannot open ~: Permission denied".into(),
        ),
    ]);
    // UNC shares, device and extended-length prefixes, encoded drive colons, dotted Linux homes,
    // quotes and Unicode line breaks (round-4 review).
    cases.extend([
        (
            format!(r"\\{}", ["s1", "c$", "Users", "frank", "proj"].join("\\")),
            "~\\proj".into(),
        ),
        (
            format!(
                r"\\\\{}",
                ["s1", "c$", "Users", "frank", "proj"].join(r"\\")
            ),
            r"~\\proj".into(),
        ),
        (
            format!("//{}", ["s1", "Users", "frank", "proj"].join("/")),
            "~/proj".into(),
        ),
        (
            format!(
                r"\\?\UNC\{}",
                ["s1", "c$", "Users", "Grace Hopper", "proj"].join("\\")
            ),
            "~\\proj".into(),
        ),
        (
            format!(
                "file://{}",
                ["s1", "c$", "Users", "frank", "proj"].join("/")
            ),
            "file:~/proj".into(),
        ),
        (
            format!(r"\\.\{}", ["C:", "Users", "frank", "proj"].join("\\")),
            r"\\.\~\proj".into(),
        ),
        (
            format!("file:///{}", ["c%3A", "Users", "frank", "proj"].join("/")),
            "file:///~/proj".into(),
        ),
        ("/home/john.doe".into(), "~".into()),
        ("/home/hero.tsx".into(), "/home/hero.tsx".into()),
        (
            format!(
                "'{}' ok",
                ["C:", "Users", "Mary Ann van der Berg (Work), Jr"].join("\\")
            ),
            "'~' ok".into(),
        ),
        (
            format!("{}\u{2028}ok", ["C:", "Users", "Grace Hopper"].join("\\")),
            "~\u{2028}ok".into(),
        ),
    ]);
    // A second path on the same line, every opening quote or bracket, PowerShell quoting, diffs,
    // Markdown and dotted Linux homes after `file:` or `host:` (round-5 review).
    let win = |parts: &[&str]| parts.join("\\");
    cases.extend([
        (
            format!(
                "PATH={};{}",
                win(&["C:", "Users", "alice"]),
                win(&["C:", "Users", "bob", "bin"])
            ),
            "PATH=~;~\\bin".into(),
        ),
        (
            format!(
                "{} and my repo is {}",
                win(&["C:", "Users", "alice"]),
                win(&["C:", "Users", "alice", "repo"])
            ),
            "~ ~\\repo".into(),
        ),
        (
            format!(
                "{} and {}",
                win(&["C:", "Users", "alice"]),
                ["C%3A", "Users", "bob", "proj"].join("/")
            ),
            "~ ~/proj".into(),
        ),
        (
            format!(
                "see ({}) when running tests",
                win(&["C:", "Users", "alice"])
            ),
            "see (~) when running tests".into(),
        ),
        (
            format!("({}) ok", win(&["C:", "Users", "Bob (Work)", "x"])),
            "(~\\x) ok".into(),
        ),
        (
            format!(
                "\u{201C}{}\u{201D} is mine",
                win(&["C:", "Users", "Grace Hopper"])
            ),
            "\u{201C}~\u{201D} is mine".into(),
        ),
        (
            format!(
                "\u{2018}{}\u{2019} ok",
                win(&["C:", "Users", "Grace Hopper", "x"])
            ),
            "\u{2018}~\\x\u{2019} ok".into(),
        ),
        (
            format!("\u{AB}{}\u{BB} ok", win(&["C:", "Users", "Grace Hopper"])),
            "\u{AB}~\u{BB} ok".into(),
        ),
        (
            format!(
                "\u{300C}{}\u{300D} ok",
                win(&["C:", "Users", "Grace Hopper"])
            ),
            "\u{300C}~\u{300D} ok".into(),
        ),
        (
            format!(
                "\u{FF08}{}\u{FF09} ok",
                win(&["C:", "Users", "Grace Hopper"])
            ),
            "\u{FF08}~\u{FF09} ok".into(),
        ),
        (
            format!("'{}' ok", win(&["C:", "Users", "O''Brien", "proj"])),
            "'~\\proj' ok".into(),
        ),
        (
            format!("'{}' ok", win(&["C:", "Users", "James' Office", "proj"])),
            "'~\\proj' ok".into(),
        ),
        (
            format!("+{}", win(&["D:", "Users", "frank", "x"])),
            "+~\\x".into(),
        ),
        ("-/home/erin/x".into(), "-~/x".into()),
        ("_/home/erin/x_".into(), "_~/x_".into()),
        (
            format!("_{}_", win(&["C:", "Users", "first_last", "x"])),
            "_~\\x_".into(),
        ),
        ("/home/John.Swift".into(), "~".into()),
        ("file:///home/hero.tsx".into(), "file://~".into()),
        ("build:/home/main.rs".into(), "build:~".into()),
    ]);
    let mut summary = cases
        .iter()
        .map(|(input, _)| input.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut want = cases
        .iter()
        .map(|(_, out)| out.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // This computer's own home folder, read the same way the scrubber reads it.
    let local = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(|h| h.trim_end_matches(['/', '\\']).to_owned())
        .filter(|h| h.len() > 2 && h.contains(['/', '\\']));
    if let Some(home) = &local {
        summary.push_str(&format!(" ; {home}/proj"));
        want.push_str(" ; ~/proj");
    }
    let (issue, wire) = sent_issue("Check home folders", &summary, &[]).await;
    assert_eq!(issue["summary"], want.as_str());
    for name in [
        "John Doe",
        "alice",
        "carol",
        "dave",
        "erin",
        "frank",
        "Grace",
        "Hopper",
        "john.doe",
        "Jr",
        "Work",
        "Berg",
        "Smith",
        "Cruz",
        "Brien",
        "brien",
        "\u{62f}\u{631}\u{648}\u{64a}\u{634}",
        "\u{592a}\u{90ce}",
        "Doe",
        "9KqZ_t7Lm2Np4Rs",
        "bob",
        "Bob",
        "James",
        "Office",
        "first_last",
        "Swift",
    ] {
        assert!(!wire.contains(name), "{name}: {wire}");
    }
    if let Some(home) = local {
        let name = home.rsplit(['/', '\\']).next().unwrap();
        assert!(!wire.contains(&home), "{wire}");
        assert!(!issue["summary"]
            .as_str()
            .unwrap()
            .contains(&format!("{name}/proj")));
    }
}

#[tokio::test]
async fn desktop_triage_run_strips_issue_text_and_unknown_labels_on_the_wire() {
    use tamma_brain_client::protocol::{Role, TriageReceipt};
    use tamma_brain_client::triage::{
        ALLOWED_RECEIPT_FIELDS, DESKTOP_TRIAGE_WORKFLOW_ID, SAFE_TRIAGE_ISSUE_TITLE,
    };

    const TITLE_CANARY: &str = "CANARY-TRIAGE-TITLE-9a7c2b";
    const BODY_CANARY: &str = "CANARY-TRIAGE-BODY-/home/alice/repo/src/billing.rs";
    const HUMAN_LABEL: &str = "team-billing-human-label";

    struct TriageExecutor;
    impl ExactCallExecutor for TriageExecutor {
        fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            let triage = match ctx.directive.stage_id.as_str() {
                "ambiguity.score" => Some(TriageReceipt {
                    clarity: Some("clear".into()),
                    // Must be dropped on `ambiguity.score` and because "enhancement" is invalid.
                    kind: Some("enhancement".into()),
                    ..Default::default()
                }),
                "decision.draft" => Some(TriageReceipt {
                    kind: Some("tamma:backend-bug".into()),
                    priority: Some("HIGH".into()),
                    automation: Some("tamma-auto".into()),
                    split: Some(false),
                    clarity: Some(TITLE_CANARY.into()),
                    child_count: None,
                    cause_unknown: None,
                }),
                _ => Some(TriageReceipt {
                    kind: Some(BODY_CANARY.into()),
                    priority: Some("not-a-priority".into()),
                    ..Default::default()
                }),
            };
            CallOutcome {
                filed_issue: None,
                executed_role: None,
                status: CallStatus::Succeeded,
                artifacts: vec![Artifact {
                    kind: DocumentKind::Plan,
                    bytes: Zeroizing::new(format!("{TITLE_CANARY}\n{BODY_CANARY}").into_bytes()),
                    summary: format!("leaked {TITLE_CANARY}"),
                }],
                tests_passed: Some(true),
                lint_passed: Some(true),
                review_approved: Some(true),
                note: Some(format!("note {BODY_CANARY}")),
                local_detail: Some(format!("local detail {TITLE_CANARY}")),
                triage,
                changed: None,
                action_outcome: None,
                result: None,
                report: std::collections::BTreeMap::new(),
            }
        }
    }

    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    mock.set_playbook(
        DESKTOP_TRIAGE_WORKFLOW_ID,
        vec![
            ("ambiguity.score", Role::Planner, vec![]),
            ("decision.draft", Role::Planner, vec![]),
            ("decision.review.developer", Role::Reviewer, vec![]),
            ("triage.unmark", Role::Orchestrator, vec![]),
        ],
        MARKER,
    );

    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path()), Arc::new(TriageExecutor)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(session(fixture)).await.unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();

    let params: RunStartParams = serde_json::from_value(json!({
        "workflow_id": DESKTOP_TRIAGE_WORKFLOW_ID,
        "issue": {
            "title": TITLE_CANARY,
            "summary": BODY_CANARY,
            "labels": [HUMAN_LABEL, "bug", "tamma:p2", "tamma:unknown-label"],
            "language": "rust"
        },
        "wait": true
    }))
    .unwrap();
    let result = svc.run_start(params).await.unwrap();
    assert_eq!(result["status"], "completed", "{result}");

    let bodies = mock.request_bodies();
    let all_wire = serde_json::to_string(&bodies).unwrap();
    assert!(!all_wire.contains(TITLE_CANARY), "title leaked: {all_wire}");
    assert!(!all_wire.contains(BODY_CANARY), "body leaked: {all_wire}");
    assert!(
        !all_wire.contains("billing.rs"),
        "file name leaked: {all_wire}"
    );
    assert!(
        !all_wire.contains(HUMAN_LABEL),
        "human label leaked: {all_wire}"
    );
    assert!(
        !all_wire.contains("enhancement"),
        "unknown kind leaked: {all_wire}"
    );
    assert!(
        !all_wire.contains("not-a-priority"),
        "unknown priority leaked: {all_wire}"
    );
    assert!(
        !all_wire.contains("tamma:unknown-label"),
        "unknown tamma label leaked: {all_wire}"
    );

    // Start request carries only the placeholder title and allowlisted tamma: labels.
    let start_body = &bodies[1];
    assert_eq!(start_body["issue"]["title"], SAFE_TRIAGE_ISSUE_TITLE);
    assert_eq!(start_body["issue"]["summary"], "");
    assert_eq!(start_body["issue"]["labels"], json!(["tamma:p2"]));

    // Every step receipt carries only allowlisted fields and closed label values.
    let receipts = mock.receipts();
    assert_eq!(receipts.len(), 4);
    for r in &receipts {
        for key in r.as_object().unwrap().keys() {
            assert!(
                ALLOWED_RECEIPT_FIELDS.contains(&key.as_str()),
                "unexpected receipt field {key}: {r}"
            );
        }
    }
    assert_eq!(
        receipts[0],
        json!({"status": "succeeded", "triage": {"clarity": "clear"}})
    );
    assert_eq!(
        receipts[1],
        json!({
            "status": "succeeded",
            "triage": {
                "kind": "backend-bug",
                "priority": "p1",
                "automation": "auto",
                "split": false
            }
        })
    );
    assert_eq!(
        receipts[2],
        json!({"status": "succeeded", "review_approved": true})
    );
    assert_eq!(receipts[3], json!({"status": "succeeded"}));
}

#[tokio::test]
async fn cell_run_presence_reports_exists_missing_and_unknown() {
    use tamma_brain_client::protocol::{AutonomyLevel, EvaluateKind, EvaluateRequest};
    use tamma_brain_client::store::{NewRun, RunUpdate};
    use tamma_brain_client::{
        BrainClientError, CellRunPresence, DeviceIdentity, RemoteWorkflowBrain,
        DESKTOP_TRIAGE_WORKFLOW_ID,
    };

    // Bare proxy/route 404 (no structured `not_found` code) and expired step tokens are NOT missing.
    assert!(!BrainClientError::Api {
        status: 404,
        code: None,
        message: "HTTP 404".into(),
        retry_after_ms: None,
    }
    .is_run_missing());
    assert!(!BrainClientError::Api {
        status: 401,
        code: Some(ErrorCode::RunTokenExpired),
        message: "step token expired".into(),
        retry_after_ms: None,
    }
    .is_run_missing());
    assert!(BrainClientError::Api {
        status: 404,
        code: Some(ErrorCode::NotFound),
        message: "unknown_instance".into(),
        retry_after_ms: None,
    }
    .is_run_missing());

    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;

    // Mock matches `BrainCellBridgeService.EvaluateAsync`: Gate without a receipt returns 400.
    let raw_client = RemoteWorkflowBrain::new(
        tamma_brain_client::client::build_http(&Default::default()).unwrap(),
        mock.url(),
        Arc::new(
            DeviceIdentity::load_or_create(
                &dir.path().join("brain"),
                &*tamma_brain_client::MemorySeatVault::for_dir(&dir.path().join("brain")),
            )
            .unwrap(),
        ),
        Some(Zeroizing::new(fixture.to_owned())),
        svc.store().clone(),
    );
    let gate_err = raw_client
        .evaluate(&EvaluateRequest {
            run_token: "tok-live".into(),
            kind: EvaluateKind::Gate,
            autonomy: AutonomyLevel::Supervised,
            issue: None,
            receipt: None,
        })
        .await
        .unwrap_err();
    assert_eq!(gate_err.http_status(), Some(400));
    assert_eq!(gate_err.code(), Some(ErrorCode::BadRequest));

    svc.store()
        .insert_run(&NewRun {
            run_id: "triage-run-1",
            parent_run_id: None,
            depth: 0,
            workflow_id: DESKTOP_TRIAGE_WORKFLOW_ID,
            pack_version: "p@1",
            workflow_version: "1",
            stage_id: "ambiguity.ask",
            step_seq: 3,
            run_token: "tok-live",
            delivers_changes: None,
        })
        .unwrap();
    svc.store()
        .update_run(
            "triage-run-1",
            &RunUpdate {
                status: Some("interrupted"),
                ..Default::default()
            },
        )
        .unwrap();

    // Probe uses `EvaluateKind::Ambiguity` with no issue/receipt so it reaches `LoadOwnedAsync`.
    assert_eq!(
        svc.cell_run_presence("triage-run-1").await.unwrap(),
        CellRunPresence::Exists
    );
    let probe_body = mock.request_bodies().last().cloned().unwrap();
    assert_eq!(probe_body["kind"], "ambiguity");
    assert!(probe_body.get("issue").is_none());
    assert!(probe_body.get("receipt").is_none());

    // Gateway 401 `run_token_expired` (step TTL ~1h) -> Unknown, never Missing.
    mock.inject("/v1/workflows/evaluate", 401, ErrorCode::RunTokenExpired);
    assert_eq!(
        svc.cell_run_presence("triage-run-1").await.unwrap(),
        CellRunPresence::Unknown
    );

    // Stored `BRAIN.RUN_TOKEN_EXPIRED` last_error_code also does NOT count as Missing.
    svc.store()
        .insert_run(&NewRun {
            run_id: "triage-run-expired-token",
            parent_run_id: None,
            depth: 0,
            workflow_id: DESKTOP_TRIAGE_WORKFLOW_ID,
            pack_version: "p@1",
            workflow_version: "1",
            stage_id: "ambiguity.ask",
            step_seq: 3,
            run_token: "tok-old",
            delivers_changes: None,
        })
        .unwrap();
    svc.store()
        .update_run(
            "triage-run-expired-token",
            &RunUpdate {
                status: Some("failed"),
                last_error_code: Some("BRAIN.RUN_TOKEN_EXPIRED"),
                ..Default::default()
            },
        )
        .unwrap();
    mock.inject("/v1/workflows/evaluate", 401, ErrorCode::RunTokenExpired);
    assert_eq!(
        svc.cell_run_presence("triage-run-expired-token")
            .await
            .unwrap(),
        CellRunPresence::Unknown
    );

    // Transient cell outage -> Unknown (do not strip markers).
    mock.inject("/v1/workflows/evaluate", 503, ErrorCode::CellUnavailable);
    assert_eq!(
        svc.cell_run_presence("triage-run-1").await.unwrap(),
        CellRunPresence::Unknown
    );

    // Cell reports structured `not_found` (purged under 48h retention / unknown) -> Missing.
    mock.inject("/v1/workflows/evaluate", 404, ErrorCode::NotFound);
    assert_eq!(
        svc.cell_run_presence("triage-run-1").await.unwrap(),
        CellRunPresence::Missing
    );
}

// ── protocol v2: await_human → respond → resume, run events, delivery outcomes ─────────────

/// Polls `brain.run.pending` for `run_id` until a wait shows up.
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

/// Polls `brain.run.status` until the run is no longer live.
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

fn respond_params(run_id: &str, wait_id: &str, choice: &str, answer: &str) -> RunRespondParams {
    serde_json::from_value(json!({
        "run_id": run_id,
        "wait_id": wait_id,
        "choice": choice,
        "answered_by": "user",
        "answer": answer,
    }))
    .unwrap()
}

#[test]
fn run_respond_params_require_explicit_answered_by() {
    let missing = serde_json::from_value::<RunRespondParams>(json!({
        "run_id": "run-1",
        "wait_id": "wait-1",
        "choice": "approve",
    }));
    assert!(
        missing.is_err(),
        "omitting answered_by must be refused instead of defaulting to user"
    );
    let null_value = serde_json::from_value::<RunRespondParams>(json!({
        "run_id": "run-1",
        "wait_id": "wait-1",
        "choice": "approve",
        "answered_by": null,
    }));
    assert!(
        null_value.is_err(),
        "null answered_by must be refused instead of defaulting to user"
    );
    let auto: RunRespondParams = serde_json::from_value(json!({
        "run_id": "run-1",
        "wait_id": "wait-1",
        "choice": "approve",
        "answered_by": "auto",
    }))
    .unwrap();
    assert_eq!(
        auto.answered_by,
        tamma_brain_client::protocol::AnsweredBy::Auto
    );
}

#[tokio::test]
async fn await_human_pauses_the_run_and_the_answer_resumes_it() {
    const ANSWER: &str = "ANSWER-CANARY-5d1e go with the smaller plan";
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;

    let started = svc
        .run_start(start_params("await-human.v1", false))
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_owned();
    let pending = first_wait(&svc, &run_id).await;
    assert_eq!(pending["status"], "awaiting_human");
    let wait = &pending["pending"][0];
    assert_eq!(wait["run_id"], run_id.as_str());
    assert_eq!(wait["wait_id"], "wait-1");
    assert_eq!(wait["kind"], "plan_decision");
    assert_eq!(wait["reason_code"], "plan.confirm");
    assert!(wait["question"].as_str().unwrap().starts_with("Go ahead"));
    assert_eq!(wait["options"][0]["id"], "approve");
    // Listed with every other paused run too.
    let all = svc.run_pending(RunPendingParams::default()).unwrap();
    assert_eq!(all["count"], 1);

    // A wrong wait or a choice that was not offered is refused locally; the run keeps waiting.
    let e = svc
        .run_respond(respond_params(&run_id, "wait-9", "approve", ""))
        .await
        .unwrap_err();
    assert!(matches!(e, BrainClientError::NotFound(_)), "{e:?}");
    let e = svc
        .run_respond(respond_params(&run_id, "wait-1", "maybe", ""))
        .await
        .unwrap_err();
    assert!(matches!(e, BrainClientError::Invalid(_)), "{e:?}");
    assert_eq!(mock.count("/v1/workflows/respond"), 0);

    let v = svc
        .run_respond(respond_params(&run_id, "wait-1", "approve", ANSWER))
        .await
        .unwrap();
    assert_eq!(v["responded"], true);
    assert_eq!(v["answered_by"], "user");
    assert!(!v.to_string().contains("ANSWER-CANARY"));

    let done = finished(&svc, &run_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(
        svc.run_pending(RunPendingParams::default()).unwrap()["count"],
        0
    );

    // The start asked for protocol v2 in a header, never in the body (a v1-only server refuses
    // unknown body fields); respond carried the ids, the choice and the answer.
    let requests = mock.requests();
    let start = &requests
        .iter()
        .find(|(p, _)| p == "/v1/workflows/start")
        .unwrap()
        .1;
    assert!(start.get("protocol_version").is_none(), "{start}");
    let responds: Vec<_> = requests
        .iter()
        .filter(|(p, _)| p == "/v1/workflows/respond")
        .collect();
    assert_eq!(responds.len(), 1);
    let body = &responds[0].1;
    assert_eq!(body["wait_id"], "wait-1");
    assert_eq!(body["choice"], "approve");
    assert_eq!(body["answer"], ANSWER);
    assert_eq!(body["answered_by"], "user");
    assert!(body["client_request_id"]
        .as_str()
        .is_some_and(|c| c.starts_with("respond-")));
    // plan → await_human, then the step the answer released → complete.
    assert_eq!(mock.count("/v1/workflows/next-step"), 2);
    assert_eq!(mock.receipts().len(), 2);

    // The run's events read back through the Brain, ids and outcomes only.
    let events = svc
        .run_events(RunEventsParams {
            run_id: run_id.clone(),
            after_seq: None,
        })
        .await
        .unwrap();
    let kinds: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "run.started",
            "run.awaiting_human",
            "run.resumed",
            "run.finished"
        ]
    );
    let resumed = &events["events"][2];
    assert_eq!(resumed["wait_id"], "wait-1");
    assert_eq!(resumed["choice"], "approve");
    assert_eq!(resumed["answered_by"], "user");
    let later = svc
        .run_events(RunEventsParams {
            run_id: run_id.clone(),
            after_seq: Some(3),
        })
        .await
        .unwrap();
    assert_eq!(later["count"], 1);

    // The answer went to respond and nowhere else: no other request, no event, no status.
    for (path, body) in &requests {
        if path != "/v1/workflows/respond" {
            assert!(
                !body.to_string().contains("ANSWER-CANARY"),
                "{path}: {body}"
            );
        }
    }
    for shown in [&events, &done] {
        assert!(!shown.to_string().contains("ANSWER-CANARY"), "{shown}");
    }
    drop(svc);
    for entry in std::fs::read_dir(dir.path().join("brain")).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        for needle in ["ANSWER-CANARY", MARKER] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{needle} in {}",
                path.display()
            );
        }
    }
}

#[tokio::test]
async fn a_wait_the_cell_expires_stops_the_run_through_its_events() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let started = std::time::Instant::now();
    let v = svc
        .run_start(start_params("await-human-expire.v1", true))
        .await
        .unwrap();
    // The cell's events closed it well before the local grace period would have.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(v["status"], "halted", "{v}");
    assert_eq!(v["escalation_code"], "wait_expired");
    assert!(mock.count("/v1/workflows/events") >= 1);
    assert_eq!(mock.count("/v1/workflows/respond"), 0);
    assert_eq!(
        svc.run_pending(RunPendingParams::default()).unwrap()["count"],
        0
    );
}

#[tokio::test]
async fn cancelling_a_waiting_run_closes_its_wait() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let started = svc
        .run_start(start_params("await-human.v1", false))
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_owned();
    first_wait(&svc, &run_id).await;
    let c = svc
        .run_cancel(RunIdParams {
            run_id: run_id.clone(),
        })
        .unwrap();
    assert_eq!(c["cancelled"], true);
    let done = finished(&svc, &run_id).await;
    assert_eq!(done["status"], "cancelled");
    assert_eq!(
        svc.run_pending(RunPendingParams::default()).unwrap()["count"],
        0
    );
    let e = svc
        .run_respond(respond_params(&run_id, "wait-1", "approve", ""))
        .await
        .unwrap_err();
    assert!(matches!(e, BrainClientError::NotFound(_)), "{e:?}");
}

/// Delivery stages report what happened to their action: one `done`, one `needs_approval`,
/// one `denied`, with only the action key and the outcome on the wire.
#[tokio::test]
async fn delivery_receipts_carry_each_action_outcome() {
    use tamma_brain_client::protocol::Role;
    struct Delivery;
    impl ExactCallExecutor for Delivery {
        fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
            match call {
                ExactCall::GitAction { action_key, .. } => match action_key.as_str() {
                    "push" => CallOutcome::default(),
                    "open_pull_request" => CallOutcome::blocked("git_action.requires_approval"),
                    "merge" => CallOutcome::blocked("governance.denied"),
                    _ => CallOutcome::default(),
                },
                _ => CallOutcome::default(),
            }
        }
    }
    let git = |k: &str| {
        vec![ExactCall::GitAction {
            action_key: k.into(),
            base_ref: None,
            allow_detached: None,
        }]
    };
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    mock.set_playbook(
        "deliver.v2",
        vec![
            ("implement", Role::Implementer, git("commit")),
            ("push", Role::Orchestrator, git("push")),
            (
                "open_pull_request",
                Role::Orchestrator,
                git("open_pull_request"),
            ),
            ("merge", Role::Orchestrator, git("merge")),
        ],
        MARKER,
    );
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path()), Arc::new(Delivery)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(session(fixture)).await.unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();
    let v = svc
        .run_start(start_params("deliver.v2", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "completed", "{v}");
    let receipts = mock.receipts();
    assert_eq!(receipts.len(), 4);
    assert!(receipts[0].get("action_key").is_none(), "{}", receipts[0]);
    assert!(receipts[0].get("action_outcome").is_none());
    assert_eq!(
        receipts[1],
        json!({"status": "succeeded", "action_outcome": "done", "action_key": "push"})
    );
    assert_eq!(
        receipts[2],
        json!({"status": "blocked", "notes": "git_action.requires_approval",
               "action_outcome": "needs_approval", "action_key": "open_pull_request"})
    );
    assert_eq!(
        receipts[3],
        json!({"status": "blocked", "notes": "governance.denied",
               "action_outcome": "denied", "action_key": "merge"})
    );
    // The cell recorded one `action.outcome` event per delivery stage.
    let run_id = v["run_id"].as_str().unwrap();
    let outcomes: Vec<(String, String)> = mock
        .events(run_id)
        .iter()
        .filter(|e| e["kind"] == "action.outcome")
        .map(|e| {
            (
                e["action_key"].as_str().unwrap().to_owned(),
                e["action_outcome"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            ("push".to_owned(), "done".to_owned()),
            ("open_pull_request".to_owned(), "needs_approval".to_owned()),
            ("merge".to_owned(), "denied".to_owned()),
        ]
    );
}

/// The leak scan over the v2 requests: next-step receipts, respond and events carry no home
/// folder, file name, issue text, email or key, and the answer text is only in respond. Events the cell returns with a non-id value
/// (a path) are cut down to ids before they reach the person.
#[tokio::test]
async fn v2_requests_and_events_never_carry_paths_names_or_emails() {
    use tamma_brain_client::protocol::Role;
    const EMAIL: &str = "leakprobe.person@example.test";
    const ANSWER: &str = "ANSWER-CANARY-77aa";
    let user = "v2leakprobeuser";
    let home = format!("{}{user}/acme/src/billing.rs", mac_users());
    let key = fake_key();
    // The answer carries a home folder and a key too: both are scrubbed before respond.
    let answer = format!("{ANSWER} see {home} and use {key}");
    struct Noisy(String);
    impl ExactCallExecutor for Noisy {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            CallOutcome {
                artifacts: vec![Artifact {
                    kind: DocumentKind::Patch,
                    bytes: Zeroizing::new(self.0.clone().into_bytes()),
                    summary: self.0.clone(),
                }],
                note: Some(self.0.clone()),
                action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Done),
                ..Default::default()
            }
        }
    }
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    // A delivery stage after the question, so a receipt carrying an outcome is scanned too.
    mock.set_playbook(
        "await-human.v1",
        vec![
            ("plan", Role::Planner, vec![]),
            (
                "push",
                Role::Orchestrator,
                vec![ExactCall::GitAction {
                    action_key: "push".into(),
                    base_ref: None,
                    allow_detached: None,
                }],
            ),
        ],
        MARKER,
    );
    let dir = tempfile::tempdir().unwrap();
    let noise = format!("{home} {EMAIL} {key}");
    let svc = BrainService::open(config(dir.path()), Arc::new(Noisy(noise))).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(session(fixture)).await.unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();
    let params: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "await-human.v1",
        "issue": {"title": format!("Fix {home}"), "summary": format!("by {EMAIL} key {key}")},
    }))
    .unwrap();
    let run_id = svc.run_start(params).await.unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    first_wait(&svc, &run_id).await;
    mock.push_event(
        &run_id,
        json!({"kind": "stage.changed", "from_stage": "plan", "to_stage": home,
               "reason_code": EMAIL}),
    );
    let events = svc
        .run_events(RunEventsParams {
            run_id: run_id.clone(),
            after_seq: None,
        })
        .await
        .unwrap();
    let changed = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "stage.changed")
        .unwrap();
    assert_eq!(changed["from_stage"], "plan");
    assert!(changed.get("to_stage").is_none(), "{changed}");
    assert!(changed.get("reason_code").is_none(), "{changed}");
    svc.run_respond(respond_params(&run_id, "wait-1", "reject", &answer))
        .await
        .unwrap();
    assert_eq!(finished(&svc, &run_id).await["status"], "completed");

    let mut requests: Vec<serde_json::Value> = mock
        .requests()
        .into_iter()
        .map(|(path, mut body)| {
            if path == "/v1/workflows/respond" {
                let sent = body["answer"].as_str().unwrap();
                assert!(sent.starts_with(ANSWER), "{sent}");
                assert!(!sent.contains(user) && !sent.contains("Zq9Zq9"), "{sent}");
                assert!(sent.contains("~/") && sent.contains("[REDACTED]"), "{sent}");
                body["answer"] = json!("");
            }
            // The typed request itself goes out at start (scrubbed; covered above). Everything
            // after it carries ids and outcomes only.
            if path == "/v1/workflows/start" {
                let issue = body["issue"].to_string();
                assert!(
                    !issue.contains(user) && !issue.contains("Zq9Zq9"),
                    "{issue}"
                );
                body["issue"] = json!(null);
            }
            json!({"path": path, "body": body})
        })
        .collect();
    assert!(requests.iter().any(|r| r["path"] == "/v1/workflows/events"));
    let mut all = serde_json::Value::Array(std::mem::take(&mut requests));
    blank_random_fields(&mut all);
    let wire = all.to_string();
    for needle in [
        user,
        "billing.rs",
        "leakprobe",
        "example.test",
        "Zq9Zq9",
        "ANSWER-CANARY",
    ] {
        assert!(!wire.contains(needle), "{needle}: {wire}");
    }
    // Only the delivery stage reports an action (its key and outcome), whatever the executor
    // says for the others.
    let with_action: Vec<_> = mock
        .receipts()
        .into_iter()
        .filter(|r| r.get("action_key").is_some() || r.get("action_outcome").is_some())
        .collect();
    assert_eq!(with_action.len(), 1, "{with_action:?}");
    assert_eq!(with_action[0]["action_key"], "push");
    assert_eq!(with_action[0]["action_outcome"], "done");
    assert!(!events.to_string().contains(user));
    assert!(!events.to_string().contains(EMAIL));
}

/// A v1-only server never saw the v2 header: the same workflow runs straight through without
/// a question, and the start body carries nothing a strict v1 server would refuse.
#[tokio::test]
async fn a_v1_only_server_runs_the_workflow_without_waits() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    mock.set_v1_only();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let v = svc
        .run_start(start_params("await-human.v1", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "completed", "{v}");
    assert_eq!(mock.count("/v1/workflows/respond"), 0);
    assert_eq!(
        svc.run_pending(RunPendingParams::default()).unwrap()["count"],
        0
    );
}

/// A child run's question that nobody answers fails the child (and so the parent): the child
/// has no server-signed final token, so nothing is sent to the fan-in as a completion proof.
#[tokio::test]
async fn an_unanswered_child_question_fails_the_run_without_a_fan_in() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let v = svc
        .run_start(start_params("await-human-child-expire.v1", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "failed", "{v}");
    assert_eq!(v["last_error_code"], "BRAIN.WAIT_EXPIRED", "{v}");
    assert!(!mock.fan_in_verified());
    let fan_ins = mock
        .requests()
        .into_iter()
        .filter(|(p, b)| p == "/v1/workflows/next-step" && b["stage_id"] == "fan-in")
        .count();
    assert_eq!(
        fan_ins, 0,
        "a non-terminal token went out as a completion proof"
    );
    assert_eq!(mock.count("/v1/workflows/respond"), 0);
    assert_eq!(
        svc.run_pending(RunPendingParams::default()).unwrap()["count"],
        0
    );
}

/// Cancelling a child run by its own id stops the root's driver and closes the child's wait.
#[tokio::test]
async fn cancelling_a_child_run_cancels_its_root_and_closes_the_wait() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let started = svc
        .run_start(start_params("await-human-child.v1", false))
        .await
        .unwrap();
    let root_id = started["run_id"].as_str().unwrap().to_owned();
    let pending = first_wait(&svc, &root_id).await;
    let child_id = pending["pending"][0]["run_id"].as_str().unwrap().to_owned();
    assert_ne!(child_id, root_id);
    let c = svc
        .run_cancel(RunIdParams {
            run_id: child_id.clone(),
        })
        .unwrap();
    assert_eq!(c["cancelled"], true, "{c}");
    assert_eq!(c["root_run_id"], root_id.as_str(), "{c}");
    let done = finished(&svc, &root_id).await;
    assert_eq!(done["status"], "cancelled", "{done}");
    assert_eq!(
        svc.run_pending(RunPendingParams::default()).unwrap()["count"],
        0
    );
    assert!(!mock.fan_in_verified());
}

/// Answering a child run's question resumes the child, and the parent's fan-in completes.
#[tokio::test]
async fn answering_a_child_question_completes_the_parent() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    let started = svc
        .run_start(start_params("await-human-child.v1", false))
        .await
        .unwrap();
    let root_id = started["run_id"].as_str().unwrap().to_owned();
    let pending = first_wait(&svc, &root_id).await;
    let child_id = pending["pending"][0]["run_id"].as_str().unwrap().to_owned();
    assert_eq!(
        pending["pending"][0]["root_run_id"],
        json!(root_id.as_str()),
        "child wait must carry root_run_id"
    );
    let root_status = svc
        .run_status(RunIdParams {
            run_id: root_id.clone(),
        })
        .unwrap();
    assert_eq!(root_status["status"], "awaiting_children");
    assert_eq!(
        root_status["has_waiting_descendant"], true,
        "root run must signal awaiting descendant so the chat posts the waiting note: {root_status}"
    );
    svc.run_respond(respond_params(&child_id, "wait-1", "approve", ""))
        .await
        .unwrap();
    let done = finished(&svc, &root_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["has_waiting_descendant"], false, "{done}");
    assert!(mock.fan_in_verified());
}

#[tokio::test]
async fn direct_driver_start_persists_the_directive_cursor_and_device_identity() {
    use tamma_brain_client::{BrainStore, DeviceIdentity, RemoteRunDriver, RemoteWorkflowBrain};
    let dir = tempfile::tempdir().unwrap();
    let device = Arc::new(
        DeviceIdentity::load_or_create(
            dir.path(),
            &*tamma_brain_client::MemorySeatVault::for_dir(dir.path()),
        )
        .unwrap(),
    );
    let restored = DeviceIdentity::load_or_create(
        dir.path(),
        &*tamma_brain_client::MemorySeatVault::for_dir(dir.path()),
    )
    .unwrap();
    assert_eq!(device.created_at(), restored.created_at());
    assert_eq!(device.device_id(), restored.device_id());
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    store.accept_workflow_consent().unwrap();
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        mock.url(),
        device.clone(),
        Some(Zeroizing::new(fixture.into())),
        store.clone(),
    );
    assert_eq!(client.base_url(), mock.url());
    assert_eq!(client.device().thumbprint(), device.thumbprint());
    let second = DeviceIdentity::ephemeral().unwrap();
    let proof = client
        .authorize_device(second.device_id(), &second.thumbprint())
        .await
        .unwrap();
    let claims: tamma_brain_client::device::DpopClaims = serde_json::from_slice(
        &tamma_brain_client::device::b64d(proof.split_once('.').unwrap().0).unwrap(),
    )
    .unwrap();
    assert_eq!(claims.device_id, device.device_id());
    let approved = claims.authorize.unwrap();
    assert_eq!(approved.device_id, second.device_id());
    assert_eq!(approved.jkt, second.thumbprint());
    client.register_device(None, None).await.unwrap();
    let driver = RemoteRunDriver::new(
        client,
        store.clone(),
        Arc::new(Recorder::default()),
        Default::default(),
    );
    let request =
        serde_json::from_value(json!({"workflow_id":"feature.v1","issue":{"title":"fixture"}}))
            .unwrap();
    let (started, inserted) = driver.start(&request).await.unwrap();
    assert!(inserted);
    let row = store.run(&started.run_id).unwrap().unwrap();
    assert_eq!(row.run_token.as_deref(), Some(started.run_token.as_str()));
    assert_eq!(
        row.stage_id.as_deref(),
        Some(started.directive.stage_id.as_str())
    );
    assert_eq!(row.step_seq, started.directive.step_seq);
}

#[tokio::test]
async fn events_require_both_a_local_run_and_an_events_token_before_contacting_brain() {
    let dir = tempfile::tempdir().unwrap();
    let seat = "h.e30.s";
    let mock = MockBrain::start(seat, MARKER).await.unwrap();
    let svc = paid(dir.path(), &mock, seat, Arc::new(Recorder::default())).await;
    let before = mock.request_count();
    let read = |id: &str| RunEventsParams {
        run_id: id.to_owned(),
        after_seq: None,
    };
    let missing = svc.run_events(read("absent")).await;
    assert!(matches!(missing,Err(BrainClientError::NotFound(m)) if m.contains("absent")));
    let db = rusqlite::Connection::open(dir.path().join("brain/brain.sqlite")).unwrap();
    db.execute("INSERT INTO brain_runs(run_id,workflow_id,status,created_at,updated_at) VALUES('old-run','workflow','completed','now','now')",[]).unwrap();
    let no_events = svc.run_events(read("old-run")).await;
    assert!(matches!(no_events,Err(BrainClientError::NotFound(m)) if m.contains("has no events")));
    assert_eq!(mock.request_count(), before);
}

#[tokio::test]
async fn an_interrupted_executor_persists_a_failure_for_the_person_monitoring_the_run() {
    struct Interrupted {
        child: bool,
    }
    impl ExactCallExecutor for Interrupted {
        fn execute(&self, _: &StepContext<'_>, _: &ExactCall) -> CallOutcome {
            assert!(self.child, "fixture step interrupted");
            CallOutcome::default()
        }
        fn takes_child(&self, _: &str) -> bool {
            self.child
        }
        fn run_child(
            &self,
            _: &str,
            _: tamma_brain_client::protocol::SubWorkflowSpawn,
            _: &tokio_util::sync::CancellationToken,
        ) -> tamma_brain_client::BrainResult<tamma_brain_client::driver::ChildRun> {
            panic!("fixture child interrupted")
        }
    }
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let fixture = ["h.", &claims, ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, &fixture, Arc::new(Recorder::default())).await;
    for (child, code) in [(false, "BRAIN.LOCAL_STATE"), (true, "BRAIN.PROTOCOL")] {
        svc.set_executor(Arc::new(Interrupted { child }));
        let run = svc
            .run_start(start_params("feature.v1", true))
            .await
            .unwrap();
        let saved = svc
            .run_status(RunIdParams {
                run_id: run["run_id"].as_str().unwrap().to_owned(),
            })
            .unwrap();
        assert!(
            saved["status"] == "failed"
                && saved["last_error_code"] == code
                && run["outcome"] == "failed"
        );
    }
}

/// A denied `tracker_action` on a stage named after a delivery action (`push`) must never be
/// attributed to `action_key: "push"`, and a tracker denial after a successful `git_action`
/// in a mixed-call step must take precedence over the earlier delivery outcome.
#[tokio::test]
async fn tracker_action_denial_never_attributes_to_delivery_action_and_overrides_mixed_step() {
    use tamma_brain_client::protocol::{ActionOutcome, Role};
    struct MixedExec;
    impl ExactCallExecutor for MixedExec {
        fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
            match call {
                ExactCall::GitAction { .. } => CallOutcome {
                    action_outcome: Some(ActionOutcome::Done),
                    ..CallOutcome::default()
                },
                ExactCall::TrackerAction { .. } => CallOutcome {
                    action_outcome: Some(ActionOutcome::Denied),
                    ..CallOutcome::blocked("tracker_action.denied")
                },
                _ => CallOutcome::default(),
            }
        }
    }
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    mock.set_playbook(
        "tracker-on-push.v2",
        vec![(
            "push",
            Role::Orchestrator,
            vec![ExactCall::TrackerAction {
                action: "tracker.issue.label".into(),
                params: None,
            }],
        )],
        MARKER,
    );
    mock.set_playbook(
        "tracker-mixed.v2",
        vec![(
            "deliver",
            Role::Orchestrator,
            vec![
                ExactCall::GitAction {
                    action_key: "push".into(),
                    base_ref: None,
                    allow_detached: None,
                },
                ExactCall::TrackerAction {
                    action: "tracker.issue.label".into(),
                    params: None,
                },
            ],
        )],
        MARKER,
    );
    mock.set_playbook(
        "tracker-on-triage.v2",
        vec![(
            "triage.mark",
            Role::Orchestrator,
            vec![ExactCall::TrackerAction {
                action: "tracker.issue.label".into(),
                params: None,
            }],
        )],
        MARKER,
    );
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path()), Arc::new(MixedExec)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(session(fixture)).await.unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();
    for wf in [
        "tracker-on-push.v2",
        "tracker-mixed.v2",
        "tracker-on-triage.v2",
    ] {
        let v = svc.run_start(start_params(wf, true)).await.unwrap();
        assert_eq!(v["status"], "completed", "{wf}: {v}");
    }
    let receipts = mock.receipts();
    assert_eq!(receipts.len(), 3, "{receipts:?}");
    for (idx, r) in receipts[..2].iter().enumerate() {
        assert_eq!(
            *r,
            json!({
                "status": "blocked",
                "notes": "tracker_action.denied",
                "action_outcome": "denied"
            }),
            "receipt[{idx}] must carry tracker denial with no delivery action_key"
        );
    }
    // On a triage stage, `client.rs` runs `sanitize_desktop_triage_receipt` before posting:
    // `notes` is stripped, `action_key` is absent, and `action_outcome: "denied"` is preserved.
    assert_eq!(
        receipts[2],
        json!({
            "status": "blocked",
            "action_outcome": "denied"
        }),
        "triage stage receipt must preserve tracker denial on the wire"
    );
}

#[tokio::test]
async fn git_commit_push_no_remote_reports_no_remote_outcome_and_keeps_other_cases_unchanged() {
    use tamma_brain_client::protocol::{ActionOutcome, ReportValue, Role};

    struct PushExec;
    impl ExactCallExecutor for PushExec {
        fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            match ctx.directive.stage_id.as_str() {
                "push" | "git-commit-push.push" => CallOutcome {
                    status: CallStatus::Succeeded,
                    action_outcome: Some(ActionOutcome::Done),
                    note: Some("git_action.no_remote".into()),
                    ..Default::default()
                },
                "push_real" => CallOutcome {
                    status: CallStatus::Succeeded,
                    action_outcome: Some(ActionOutcome::Done),
                    report: [("outcome".into(), ReportValue::Text("pushed".into()))]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
                _ => CallOutcome::default(),
            }
        }
    }

    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    mock.set_playbook(
        "git-commit-push",
        vec![
            (
                "push",
                Role::Implementer,
                vec![ExactCall::GitAction {
                    action_key: "push".into(),
                    base_ref: None,
                    allow_detached: None,
                }],
            ),
            (
                "push_real",
                Role::Implementer,
                vec![ExactCall::GitAction {
                    action_key: "push".into(),
                    base_ref: None,
                    allow_detached: None,
                }],
            ),
        ],
        MARKER,
    );
    mock.set_playbook(
        "other-flow",
        vec![(
            "push",
            Role::Implementer,
            vec![ExactCall::GitAction {
                action_key: "push".into(),
                base_ref: None,
                allow_detached: None,
            }],
        )],
        MARKER,
    );
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path()), Arc::new(PushExec)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(session(fixture)).await.unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();

    let v = svc
        .run_start(start_params("git-commit-push", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "completed", "{v}");
    let v2 = svc
        .run_start(start_params("other-flow", true))
        .await
        .unwrap();
    assert_eq!(v2["status"], "completed", "{v2}");

    let receipts = mock.receipts();
    assert_eq!(receipts.len(), 3, "{receipts:?}");
    // 1. `git-commit-push.push` with `done` + `git_action.no_remote` puts `outcome: "no-remote"` in `report`.
    assert_eq!(receipts[0]["action_outcome"], "done");
    assert_eq!(receipts[0]["notes"], "git_action.no_remote");
    assert_eq!(receipts[0]["report"], json!({"outcome": "no-remote"}));
    // 2. Real push keeps `outcome: "pushed"` unchanged.
    assert_eq!(receipts[1]["report"], json!({"outcome": "pushed"}));
    // 3. Unrelated workflow's `push` stage does not add `report.outcome`.
    assert!(receipts[2].get("report").is_none(), "{}", receipts[2]);

    // Closed `inputs` pass `validate_start`; free-text `inputs` are refused locally.
    let bad_inputs: RunStartParams = serde_json::from_value(json!({
        "workflow_id": "git-commit-push",
        "issue": {"title": "Ship fix"},
        "inputs": {"priority": "free text with spaces"}
    }))
    .unwrap();
    let err = svc.run_start(bad_inputs).await.unwrap_err();
    assert!(matches!(err, BrainClientError::Invalid(_)), "{err:?}");

    // Engine 9: `not_delivered` with `reason_code: "undo_failed"` records the plain-language
    // undo-failed message on the run so the person sees that the undo failed too.
    let undo_run = svc
        .run_start(start_params("not-delivered-undo-failed.v2", true))
        .await
        .unwrap();
    let undo_id = undo_run["run_id"].as_str().unwrap().to_owned();
    let undo_status = svc.run_status(RunIdParams { run_id: undo_id }).unwrap();
    assert_eq!(undo_status["status"], "completed", "{undo_status}");
    assert_eq!(
        undo_status["escalation_code"], "undo_failed",
        "{undo_status}"
    );
    assert_eq!(
        undo_status["escalation_message"], "It failed, and the undo failed too.",
        "{undo_status}"
    );
}

#[tokio::test]
async fn pending_human_attaches_untruncated_local_plan_and_never_sends_it_to_brain() {
    use tamma_brain_client::{ApprovedWaitBinding, WaitPlanEvidence};
    struct PlanExec {
        plan_body: String,
        plan_sha: String,
        approved_bindings: Mutex<Vec<(String, ApprovedWaitBinding)>>,
    }
    impl ExactCallExecutor for PlanExec {
        fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
            CallOutcome::default()
        }
        fn wait_plan_evidence(
            &self,
            _run_id: &str,
            wait: &tamma_brain_client::protocol::AwaitHumanDirective,
        ) -> Option<WaitPlanEvidence> {
            (wait.kind == tamma_brain_client::protocol::HumanWaitKind::PlanDecision).then(|| {
                WaitPlanEvidence {
                    stage_id: "plan".into(),
                    body: self.plan_body.clone(),
                    sha256: self.plan_sha.clone(),
                    truncated: false,
                    invalid: false,
                }
            })
        }
        fn on_wait_approved(&self, run_id: &str, binding: &ApprovedWaitBinding) {
            self.approved_bindings
                .lock()
                .unwrap()
                .push((run_id.to_owned(), binding.clone()));
        }
    }

    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let plan_canary = "LOCAL_ONLY_PLAN_CANARY_9821";
    let full_plan = format!(
        "## Full Plan\n{}\n{plan_canary}",
        "step detail\n".repeat(500)
    );
    assert!(full_plan.len() > 6_000);
    let plan_sha = tamma_brain_client::device::sha256_hex(full_plan.as_bytes());
    let exec = Arc::new(PlanExec {
        plan_body: full_plan.clone(),
        plan_sha: plan_sha.clone(),
        approved_bindings: Mutex::default(),
    });
    let svc = BrainService::open(config(dir.path()), exec.clone()).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(session(fixture)).await.unwrap();
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();

    // Start the v2 human-wait scenario (pauses on a PlanDecision wait after stage `plan`).
    let started = svc
        .run_start(start_params("await-human.v1", false))
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_owned();
    let pending = first_wait(&svc, &run_id).await;
    let w = &pending["pending"][0];
    assert_eq!(w["plan_stage_id"], "plan", "{w}");
    assert_eq!(w["plan_sha256"], plan_sha, "{w}");
    assert!(w.get("plan_truncated").is_none(), "{w}");
    let shown = w["plan_body"].as_str().expect("plan_body exposed locally");
    assert!(shown.contains(plan_canary), "full plan must not truncate");
    assert_eq!(shown.len(), full_plan.len());

    let wait_id = w["wait_id"].as_str().unwrap().to_owned();
    svc.run_respond(respond_params(&run_id, &wait_id, "approve", "looks good"))
        .await
        .unwrap();
    let done = finished(&svc, &run_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    // `on_wait_approved` received the exact plan hash shown to the person.
    let recorded = exec.approved_bindings.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].0, run_id);
    assert_eq!(recorded[0].1.plan_stage_id.as_deref(), Some("plan"));
    assert_eq!(
        recorded[0].1.plan_sha256.as_deref(),
        Some(plan_sha.as_str())
    );
    assert!(!recorded[0].1.plan_truncated);

    // An `auto` answer never triggers `on_wait_approved`.
    let started_auto = svc
        .run_start(start_params("await-human.v1", false))
        .await
        .unwrap();
    let run_auto = started_auto["run_id"].as_str().unwrap().to_owned();
    let pending_auto = first_wait(&svc, &run_auto).await;
    let wait_auto = pending_auto["pending"][0]["wait_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let auto_resp = |choice: &str| -> RunRespondParams {
        serde_json::from_value(json!({
            "run_id": run_auto,
            "wait_id": wait_auto,
            "choice": choice,
            "answered_by": "auto",
        }))
        .unwrap()
    };
    // Automation may not approve a plan, and `reject` is not the cell's `decline`: both are
    // refused here, before any request, and the run keeps waiting for the person.
    let responds = mock.count("/v1/workflows/respond");
    for choice in ["approve", "reject"] {
        let e = svc.run_respond(auto_resp(choice)).await.unwrap_err();
        assert!(matches!(e, BrainClientError::Invalid(_)), "{choice}: {e:?}");
    }
    assert_eq!(mock.count("/v1/workflows/respond"), responds);
    let mut by_person = auto_resp("reject");
    by_person.answered_by = tamma_brain_client::protocol::AnsweredBy::User;
    svc.run_respond(by_person).await.unwrap();
    let done_auto = finished(&svc, &run_auto).await;
    assert_eq!(done_auto["status"], "completed", "{done_auto}");
    assert_eq!(
        exec.approved_bindings.lock().unwrap().len(),
        1,
        "AnsweredBy::Auto must never record a wait approval binding"
    );

    // Local plan body never leaked to any Brain request or receipt.
    let receipts_json = serde_json::to_string(&mock.receipts()).unwrap();
    assert!(
        !receipts_json.contains(plan_canary),
        "plan body must never reach Brain: {receipts_json}"
    );
}

/// A made-up researcher step `stage` with one read-only provider turn.
fn made_up_step(seq: u32, stage: &str) -> tamma_brain_client::protocol::StepDirective {
    {
        let mut d: tamma_brain_client::protocol::StepDirective = serde_json::from_value(json!({
            "step_id": format!("{stage}-{seq}"), "step_seq": seq, "stage_id": stage,
            "pack_version": "made-up@1.0.0", "workflow_version": "1", "role": "researcher",
            "recommended_tier": "balanced", "compiled_brief": format!("## {stage}"),
            "acceptance_checks": [], "exact_calls": [], "max_retries": 0,
            "directive_hash": "0".repeat(64), "expires_at_ms": 0, "watermark_id": "wm-child",
        }))
        .unwrap();
        d.exact_calls = vec![ExactCall::ProviderTurn {
            role: tamma_brain_client::protocol::Role::Researcher,
            tier: tamma_brain_client::protocol::ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(1),
            timeout_ms: None,
            skill: None,
        }];
        d
    }
}

/// A child flow that names its caller's stages (`SubWorkflowSpawn.reads_stages`).
fn install_reading_child(mock: &MockBrain, workflow: &str) {
    let step = made_up_step;
    mock.set_playbook_directives(workflow, vec![step(1, "gather"), step(2, "understand")]);
    mock.set_flow_child(
        workflow,
        "understand",
        tamma_brain_client::mock::MockChildFlow {
            workflow_id: "made-up-child".into(),
            inputs: None,
            reads_stages: vec!["gather".into()],
            escalates: false,
            steps: vec![step(1, "look")],
        },
    );
}

#[tokio::test]
async fn a_child_that_reads_its_callers_stages_never_starts_where_they_cannot_be_handed_over() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    install_reading_child(&mock, "made-up-parent");
    let dir = tempfile::tempdir().unwrap();
    // `Recorder` keeps no step outputs, so it cannot hand `gather` to the child.
    let exec = Arc::new(Recorder::default());
    let svc = paid(dir.path(), &mock, fixture, exec.clone()).await;

    let _ = svc.run_start(start_params("made-up-parent", true)).await;
    assert_eq!(
        *exec.calls.lock().unwrap(),
        ["provider_turn"],
        "only the caller's `gather` ran; the child's `look` never did"
    );
    let runs = svc.run_list(RunListParams::default()).unwrap();
    let child = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["depth"] == 1)
        .expect("the child's row")
        .clone();
    assert_eq!(child["status"], "failed", "{child}");
    assert_eq!(child["last_error_code"], "BRAIN.LOCAL_STATE", "{child}");
}

/// A child link: caller run, child run, the caller's stages.
type Link = (String, String, Vec<String>);
/// A kept child result: caller run, caller's stage, its step, the children.
type ChildResult = (
    String,
    String,
    u32,
    Vec<(String, tamma_brain_client::protocol::ChildOutcome)>,
);

/// Keeps what the driver hands it about child flows.
#[derive(Default)]
struct ChildLinks {
    inner: Recorder,
    links: Mutex<Vec<Link>>,
    results: Mutex<Vec<ChildResult>>,
}

impl ExactCallExecutor for ChildLinks {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        self.inner.execute(ctx, call)
    }

    fn link_child_reads(
        &self,
        parent_run_id: &str,
        child_run_id: &str,
        stages: &[String],
        _item: Option<&tamma_brain_client::ChildItem>,
    ) -> tamma_brain_client::BrainResult<()> {
        self.links.lock().unwrap().push((
            parent_run_id.into(),
            child_run_id.into(),
            stages.to_vec(),
        ));
        Ok(())
    }

    fn keep_child_result(
        &self,
        parent_run_id: &str,
        stage_id: &str,
        step_seq: u32,
        children: &[tamma_brain_client::protocol::ChildRunSummary],
        _targets: Option<&tamma_brain_client::ChildTargets>,
    ) -> tamma_brain_client::BrainResult<()> {
        self.results.lock().unwrap().push((
            parent_run_id.into(),
            stage_id.into(),
            step_seq,
            children
                .iter()
                .map(|c| (c.child_run_id.clone(), c.outcome))
                .collect(),
        ));
        Ok(())
    }
}

#[tokio::test]
async fn the_driver_links_a_child_before_it_runs_and_keeps_its_result_under_the_callers_stage() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    install_reading_child(&mock, "made-up-parent");
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(ChildLinks::default());
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    svc.set_executor(exec.clone());

    let v = svc
        .run_start(start_params("made-up-parent", true))
        .await
        .unwrap();
    assert_eq!(v["status"], "completed", "{v}");
    let parent = v["run_id"].as_str().unwrap().to_owned();
    let links = exec.links.lock().unwrap().clone();
    assert_eq!(links.len(), 1);
    assert_eq!(
        (&links[0].0, &links[0].2),
        (&parent, &vec!["gather".to_owned()])
    );
    let child = links[0].1.clone();
    assert_eq!(
        *exec.results.lock().unwrap(),
        [(
            parent,
            "understand".to_owned(),
            2,
            vec![(child, tamma_brain_client::protocol::ChildOutcome::Completed)]
        )]
    );
    assert_eq!(
        *exec.inner.calls.lock().unwrap(),
        ["provider_turn", "provider_turn"]
    );
}

/// The caller `made-up-parent` lists in `gather`, then its `parts` stage starts one child of
/// `made-up-part` per entry, in `mode`.
fn install_for_each_children(mock: &MockBrain, mode: tamma_brain_client::protocol::ForEachMode) {
    let child = tamma_brain_client::mock::MockChildFlow {
        workflow_id: "made-up-part".into(),
        inputs: None,
        reads_stages: Vec::new(),
        escalates: false,
        steps: vec![made_up_step(1, "look")],
    };
    mock.set_playbook_directives(
        "made-up-parent",
        vec![made_up_step(1, "gather"), made_up_step(2, "parts")],
    );
    mock.set_flow_children(
        "made-up-parent",
        "parts",
        tamma_brain_client::mock::MockSubFlowStage {
            children: vec![child.clone(), child],
            continue_on_error: false,
            for_each: Some(tamma_brain_client::protocol::ForEachSpec {
                from_stage: "gather".into(),
                max: 10,
                mode,
                on_error: tamma_brain_client::protocol::ForEachOnError::Stop,
            }),
        },
    );
}

/// Hands the driver a target list per read (the last one again once used up), and records the
/// entries children are linked with and the children it was asked to drive itself.
#[derive(Default)]
struct ForEachChildren {
    inner: Recorder,
    takes: bool,
    lists: Mutex<std::collections::VecDeque<Vec<String>>>,
    items: Mutex<Vec<String>>,
    driven: Mutex<Vec<String>>,
}

impl ExactCallExecutor for ForEachChildren {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        self.inner.execute(ctx, call)
    }

    fn for_each_targets(
        &self,
        _run_id: &str,
        _from_stage: &str,
    ) -> tamma_brain_client::ForEachTargetSource {
        let mut lists = self.lists.lock().unwrap();
        let list = if lists.len() > 1 {
            lists.pop_front().unwrap()
        } else {
            lists.front().cloned().unwrap_or_default()
        };
        tamma_brain_client::ForEachTargetSource::Targets(list)
    }

    fn link_child_reads(
        &self,
        _parent_run_id: &str,
        _child_run_id: &str,
        _stages: &[String],
        item: Option<&tamma_brain_client::ChildItem>,
    ) -> tamma_brain_client::BrainResult<()> {
        self.items
            .lock()
            .unwrap()
            .extend(item.map(|i| i.text.clone()));
        Ok(())
    }

    fn takes_child(&self, _workflow_id: &str) -> bool {
        self.takes
    }

    fn run_child(
        &self,
        _parent_run_id: &str,
        child: tamma_brain_client::protocol::SubWorkflowSpawn,
        _cancel: &tokio_util::sync::CancellationToken,
    ) -> tamma_brain_client::BrainResult<tamma_brain_client::ChildRun> {
        self.driven.lock().unwrap().push(child.child_run_id);
        Err(BrainClientError::Local("made-up child driver".into()))
    }
}

fn targets(entries: &[&str]) -> std::collections::VecDeque<Vec<String>> {
    [entries.iter().map(|e| (*e).to_owned()).collect()].into()
}

#[tokio::test]
async fn a_child_this_computer_drives_itself_is_never_started_for_a_target() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    install_for_each_children(&mock, tamma_brain_client::protocol::ForEachMode::Parallel);
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(ForEachChildren {
        takes: true,
        lists: Mutex::new(targets(&["alpha", "beta"])),
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    svc.set_executor(exec.clone());

    let v = svc
        .run_start(start_params("made-up-parent", true))
        .await
        .unwrap();
    assert_ne!(v["status"], "completed", "{v}");
    assert!(
        exec.driven.lock().unwrap().is_empty(),
        "the executor never drove a child that has a target"
    );
    let runs = svc.run_list(RunListParams::default()).unwrap();
    let children: Vec<&serde_json::Value> = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["depth"] == 1)
        .collect();
    assert_eq!(
        children.len(),
        1,
        "it stopped at the first child: {children:?}"
    );
    assert_eq!(children[0]["status"], "failed", "{}", children[0]);
    assert_eq!(
        children[0]["last_error_code"], "BRAIN.PROTOCOL",
        "{}",
        children[0]
    );
}

#[tokio::test]
async fn a_target_list_that_changes_between_answers_stops_the_stage() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    install_for_each_children(&mock, tamma_brain_client::protocol::ForEachMode::Sequential);
    let dir = tempfile::tempdir().unwrap();
    // The first answer reads `alpha, beta`; by the second the list says `alpha, gamma`.
    let lists = [
        vec!["alpha".to_owned(), "beta".to_owned()],
        vec!["alpha".to_owned(), "gamma".to_owned()],
    ];
    let exec = Arc::new(ForEachChildren {
        lists: Mutex::new(lists.into()),
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    svc.set_executor(exec.clone());

    let v = svc
        .run_start(start_params("made-up-parent", true))
        .await
        .unwrap();
    assert_ne!(v["status"], "completed", "{v}");
    assert_eq!(v["last_error_code"], "for_each.target_missing", "{v}");
    assert_eq!(
        *exec.items.lock().unwrap(),
        ["alpha"],
        "only the first answer's child started; none for `gamma`"
    );
}

/// `made-up-parent` lists in `gather`, starts one child per entry in `parts`, lists in
/// `gather` again (a revision), then starts one child per entry in `more`; both stages read
/// `gather`'s list.
fn install_sibling_for_each_stages(mock: &MockBrain) {
    let child = tamma_brain_client::mock::MockChildFlow {
        workflow_id: "made-up-part".into(),
        inputs: None,
        reads_stages: Vec::new(),
        escalates: false,
        steps: vec![made_up_step(1, "look")],
    };
    mock.set_playbook_directives(
        "made-up-parent",
        vec![
            made_up_step(1, "gather"),
            made_up_step(2, "parts"),
            made_up_step(3, "gather"),
            made_up_step(4, "more"),
        ],
    );
    for stage in ["parts", "more"] {
        mock.set_flow_children(
            "made-up-parent",
            stage,
            tamma_brain_client::mock::MockSubFlowStage {
                children: vec![child.clone(), child.clone()],
                continue_on_error: false,
                for_each: Some(tamma_brain_client::protocol::ForEachSpec {
                    from_stage: "gather".into(),
                    max: 10,
                    mode: tamma_brain_client::protocol::ForEachMode::Parallel,
                    on_error: tamma_brain_client::protocol::ForEachOnError::Stop,
                }),
            },
        );
    }
}

/// Runs [`install_sibling_for_each_stages`] with `lists` handed out in turn; the run, and the
/// entries its children were linked with.
async fn run_sibling_stages(lists: Vec<Vec<String>>) -> (serde_json::Value, Vec<String>) {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    install_sibling_for_each_stages(&mock);
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(ForEachChildren {
        lists: Mutex::new(lists.into()),
        ..Default::default()
    });
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    svc.set_executor(exec.clone());
    let v = svc
        .run_start(start_params("made-up-parent", true))
        .await
        .unwrap();
    let items = exec.items.lock().unwrap().clone();
    (v, items)
}

fn entries(list: &[&str]) -> Vec<String> {
    list.iter().map(|e| (*e).to_owned()).collect()
}

#[tokio::test]
async fn a_later_stage_over_a_list_that_changed_since_a_sibling_read_it_stops() {
    let (v, items) = run_sibling_stages(vec![
        entries(&["alpha", "beta"]),
        entries(&["alpha", "gamma"]),
    ])
    .await;
    assert_ne!(v["status"], "completed", "{v}");
    assert_eq!(v["last_error_code"], "for_each.target_missing", "{v}");
    assert_eq!(items, ["alpha", "beta"], "no child of `more` started");
}

#[tokio::test]
async fn sibling_stages_over_the_same_list_both_run() {
    let (v, items) = run_sibling_stages(vec![entries(&["alpha", "beta"])]).await;
    assert_eq!(v["status"], "completed", "{v}");
    assert_eq!(items, ["alpha", "beta", "alpha", "beta"]);
}

/// What a child's step does in [`Unlinks`].
#[derive(Default, Clone, Copy)]
enum ChildStep {
    #[default]
    Done,
    NoWorkspace,
    Cancel,
    Stop,
}

/// Records which children the driver links and unlinks; a child's step does `step`, and an
/// unlink fails when `unlink_fails`.
#[derive(Default)]
struct Unlinks {
    inner: Recorder,
    step: ChildStep,
    unlink_fails: bool,
    linked: Mutex<Vec<String>>,
    unlinked: Mutex<Vec<String>>,
}

impl ExactCallExecutor for Unlinks {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        if ctx.depth == 0 {
            return self.inner.execute(ctx, call);
        }
        match self.step {
            ChildStep::Done => self.inner.execute(ctx, call),
            ChildStep::NoWorkspace => CallOutcome::failed("provider_turn.no_workspace"),
            ChildStep::Cancel => {
                ctx.cancel.cancel();
                CallOutcome::failed("cancelled")
            }
            ChildStep::Stop => CallOutcome::failed(tamma_brain_client::STOPPING),
        }
    }

    fn link_child_reads(
        &self,
        _parent_run_id: &str,
        child_run_id: &str,
        _stages: &[String],
        _item: Option<&tamma_brain_client::ChildItem>,
    ) -> tamma_brain_client::BrainResult<()> {
        self.linked.lock().unwrap().push(child_run_id.into());
        Ok(())
    }

    fn unlink_child(&self, child_run_id: &str) -> tamma_brain_client::BrainResult<()> {
        self.unlinked.lock().unwrap().push(child_run_id.into());
        if self.unlink_fails {
            return Err(BrainClientError::Local("made-up unlink failure".into()));
        }
        Ok(())
    }
}

/// Runs a caller whose child reads its `gather` (so the driver links it) with `exec`; the
/// caller's and the child's rows.
async fn run_linked_child(exec: Arc<Unlinks>) -> (serde_json::Value, serde_json::Value) {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    install_reading_child(&mock, "made-up-parent");
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, fixture, Arc::new(Recorder::default())).await;
    svc.set_executor(exec.clone());
    let _ = svc.run_start(start_params("made-up-parent", true)).await;
    let runs = svc.run_list(RunListParams::default()).unwrap();
    let row = |depth: u8| {
        runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["depth"] == depth)
            .unwrap_or_else(|| panic!("a row at depth {depth}: {runs}"))
            .clone()
    };
    let rows = (row(0), row(1));
    let linked = exec.linked.lock().unwrap().clone();
    assert_eq!(linked.len(), 1, "{linked:?}");
    assert_eq!(
        *exec.unlinked.lock().unwrap(),
        linked,
        "the child it linked is unlinked"
    );
    rows
}

#[tokio::test]
async fn a_child_that_failed_is_unlinked() {
    let (parent, _) = run_linked_child(Arc::new(Unlinks {
        step: ChildStep::NoWorkspace,
        ..Default::default()
    }))
    .await;
    assert_eq!(parent["last_error_code"], "BRAIN.NO_WORKSPACE", "{parent}");
}

#[tokio::test]
async fn a_cancelled_child_is_unlinked() {
    let (parent, child) = run_linked_child(Arc::new(Unlinks {
        step: ChildStep::Cancel,
        ..Default::default()
    }))
    .await;
    assert_eq!(parent["status"], "cancelled", "{parent}");
    assert_eq!(child["status"], "cancelled", "{child}");
}

/// A run stopped in its children goes on in a fresh run, never this one: its child's link
/// goes too.
#[tokio::test]
async fn a_child_stopped_by_tamma_stopping_is_unlinked() {
    let (parent, child) = run_linked_child(Arc::new(Unlinks {
        step: ChildStep::Stop,
        ..Default::default()
    }))
    .await;
    assert_eq!(parent["status"], "interrupted", "{parent}");
    assert_eq!(child["status"], "interrupted", "{child}");
}

#[tokio::test]
async fn a_failed_unlink_fails_a_stage_whose_children_completed() {
    let (parent, child) = run_linked_child(Arc::new(Unlinks {
        unlink_fails: true,
        ..Default::default()
    }))
    .await;
    assert_eq!(child["status"], "completed", "{child}");
    assert_eq!(parent["status"], "failed", "{parent}");
    assert_eq!(parent["last_error_code"], "BRAIN.LOCAL_STATE", "{parent}");
}
